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

use super::dl_card::{CardAx, CardKind, CardPremise, CardQuery, CardTarget, FillerExpr};
use super::horn::RoleBox;
use super::index::{
    Axioms, BOTTOM, Ex, Halt, Interner, NO_ROLE, Node, Role, RoleDisjointGroup, RoleName, Scope,
    TOP, role_disjoint_pair,
};
use crate::model::*;
use crate::vocab;
use rustc_hash::{FxHashMap, FxHashSet};

/// Item 728 / item 896 (R4) clause for a cardinality in a negative position:
/// `(guard, n - 1, role, qualifier, head)`.
pub type LazyAx = (Option<Ex>, u32, Role, Ex, Vec<Ex>);

/// What the normalization of a Tier D run adds beside the normalized axioms.
#[derive(Default)]
pub struct DlAx {
    pub(super) theory: Option<std::sync::Arc<super::dl_data::Theory>>,
    /// the clauses with two or more disjuncts: the body's expressions, which hold of x
    /// together, and the head's, of which one does; an empty body is `owl:Thing`
    pub clauses: Vec<(Vec<Ex>, Vec<Ex>)>,
    /// for each existential restriction, the fresh class whose context is its
    /// hypothetical successor, with the empty core
    pub hyp: FxHashMap<Ex, Ex>,
    /// the at-most restrictions `M ⊑ ≤n S.B`: the holder M, n, S and B, ⊤ when unqualified
    pub atmost: Vec<(Ex, u32, Role, Ex)>,
    /// the pairs of disjoint roles
    /// declared groups of disjoint object roles (asymmetry represented as `[p, inv(p)]`)
    pub rdis: Vec<RoleDisjointGroup>,
    /// Simple irreflexive roles whose loops the rooted rules check.
    pub irreflexive: Vec<Role>,
    /// whether the run takes a number restriction, so that successors can be equal
    pub counting: bool,
    /// in a run with individuals, nominals or the universal property, the fresh class
    /// whose context is the root, where the constants' facts meet
    pub root: Option<Ex>,
    /// in a rooted run with counting, the minimum restrictions: a holder M and the
    /// existential restrictions whose successor terms differ, `M(x) → f_i(x) ≉ f_j(x)`,
    /// and the same in a run without the root that counts a loop (item 1555)
    pub ne: Vec<(Ex, Vec<Ex>)>,
    /// whether a run without the root that counts a loop gave each minimum's holder its
    /// own witness terms, in place of witness classes disjoint everywhere (item 1555)
    pub per_holder: bool,
    /// item 728 / item 896 (R4) clauses for an exact or minimum cardinality in a negative
    /// position, `[guard(x) ∧] r_B(x, z_1) ∧ … ∧ r_B(x, z_n) → head ⊔ ⋁ z_i ≈ z_j`: the
    /// optional guard expression over x, the bound `n - 1` that the at-most rule counts
    /// to, the role, the filler's negative form B (⊤ when unqualified), and the head's
    /// atoms over x
    pub lazy: Vec<LazyAx>,
    /// Whether an unrooted counting run orders its number restrictions by entailment.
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
    /// Algebraic cardinality premises, negative targets, and filler atom table (item 603).
    pub(crate) card: CardAx,
    /// The guarded dispatch that the index builds for the run, as the bits of
    /// [`super::dl_absorb`]. None by default, so an index made without the normalization
    /// keeps the plain postings.
    pub absorb: u8,
}

impl DlAx {
    pub fn bytes_poll<E>(&self, tick: &mut impl FnMut(usize) -> Result<(), E>) -> Result<usize, E> {
        // every slot of a table is counted once at its capacity, and each slot's own
        // buffers in the walk, so that spare slots count as the allocation holds them
        let mut total = self.theory.as_ref().map_or(0, |t| t.bytes())
            + super::saturate::table_bytes(self.hyp.capacity(), 8)
            + self.clauses.capacity() * std::mem::size_of::<(Vec<Ex>, Vec<Ex>)>()
            + self.atmost.capacity() * 16
            + self.rdis.capacity() * std::mem::size_of::<RoleDisjointGroup>()
            + self.irreflexive.capacity() * size_of::<Role>()
            + self.ne.capacity() * std::mem::size_of::<(Ex, Vec<Ex>)>()
            + self.lazy.capacity() * std::mem::size_of::<LazyAx>()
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
        for g in &self.rdis {
            tick(1)?;
            total = total.saturating_add(
                g.capacity()
                    .saturating_mul(std::mem::size_of::<(Role, bool)>()),
            );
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
        total = total.saturating_add(self.card.bytes_poll(tick)?);
        Ok(total)
    }

    pub fn logical_bytes(&self) -> usize {
        self.theory.as_ref().map_or(0, |t| t.bytes())
            + self
                .clauses
                .iter()
                .map(|(b, h)| 48 + (b.len() + h.len()) * 4)
                .sum::<usize>()
            + super::saturate::table_bytes(self.hyp.len(), 8)
            + self.atmost.len() * 16
            + self
                .rdis
                .iter()
                .map(|g| {
                    std::mem::size_of::<RoleDisjointGroup>()
                        + g.len() * std::mem::size_of::<(Role, bool)>()
                })
                .sum::<usize>()
            + self.irreflexive.len() * size_of::<Role>()
            + self.ne.len() * std::mem::size_of::<(Ex, Vec<Ex>)>()
            + self.ne.iter().map(|(_, es)| es.len() * 4).sum::<usize>()
            + self.lazy.len() * std::mem::size_of::<LazyAx>()
            + self
                .lazy
                .iter()
                .map(|(_, _, _, _, h)| h.len() * 4)
                .sum::<usize>()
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
            + self.card.logical_bytes()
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
/// through its dual, and so is disjointness of checker properties, in unrooted and
/// rooted runs alike (roadmap items 1388 and 1599). Both kinds of data attempt take the definitions
/// their components read, as the Horn rules do (roadmap item 1599). The answer only
/// selects the axioms whose tier the run reports.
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
    (rooted || !it.has_nominals())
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
    (rooted || !it.has_nominals())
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
    rdis: Vec<RoleDisjointGroup>,
    /// the irreflexive roles, which must be simple
    irreflexive: Vec<Role>,
    reflexive: Vec<Role>,
    /// the minimum restrictions of a rooted run with counting, as [`DlAx::ne`]
    ne: Vec<(Ex, Vec<Ex>)>,
    /// item 728 / item 896 (R4) clauses of a cardinality in a negative position, as [`DlAx::lazy`]
    lazy: Vec<LazyAx>,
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
    /// Algebraic cardinality premises, targets, universals, ranges, and max-0 simple-role checks
    /// recorded when algebraic mode is enabled.
    card_premises: Vec<CardPremise>,
    card_targets: Vec<CardTarget>,
    card_universals: Vec<(Ex, Role, FillerExpr)>,
    card_ranges: Vec<(Role, FillerExpr)>,
    card_max0_roles: Vec<Role>,
    /// Incrementally maintained inner-buffer bytes matching [`Out::bytes_poll`] for
    /// `disjoint`, `chains`, `clauses`, `ne`, `lazy`, and algebraic card buffers.
    inner_bytes: usize,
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
    least: usize,
    inverse: bool,
    witnesses: bool,
    dt_ranges: usize,
    functional: usize,
    dt_disjoint: usize,
    card_premises: usize,
    card_targets: usize,
    card_universals: usize,
    card_ranges: usize,
    card_max0_roles: usize,
    inner_bytes: usize,
}

fn vec_bytes<T>(v: &Vec<T>) -> Option<usize> {
    v.capacity().checked_mul(std::mem::size_of::<T>())
}

fn sum_bytes(parts: &[Option<usize>]) -> Option<usize> {
    let mut total = 0usize;
    for &part in parts {
        total = total.checked_add(part?)?;
    }
    Some(total)
}

fn vec_grow_for<T>(v: &Vec<T>, add: usize) -> Option<usize> {
    if add == 0 {
        return Some(0);
    }
    let needed = v.len().checked_add(add)?;
    if needed <= v.capacity() {
        return Some(0);
    }
    let sz = std::mem::size_of::<T>();
    let min_cap = if sz == 1 {
        8
    } else if sz <= 1024 {
        4
    } else {
        1
    };
    let next = v.capacity().checked_mul(2)?.max(needed).max(min_cap);
    next.checked_mul(sz)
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
            least: self.least.len(),
            inverse: self.inverse,
            witnesses: self.witnesses,
            dt_ranges: self.dt_ranges.len(),
            functional: self.functional.len(),
            dt_disjoint: self.dt_disjoint.len(),
            card_premises: self.card_premises.len(),
            card_targets: self.card_targets.len(),
            card_universals: self.card_universals.len(),
            card_ranges: self.card_ranges.len(),
            card_max0_roles: self.card_max0_roles.len(),
            inner_bytes: self.inner_bytes,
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
        self.least.truncate(m.least);
        self.inverse = m.inverse;
        self.witnesses = m.witnesses;
        self.dt_ranges.truncate(m.dt_ranges);
        self.functional.truncate(m.functional);
        self.dt_disjoint.truncate(m.dt_disjoint);
        self.card_premises.truncate(m.card_premises);
        self.card_targets.truncate(m.card_targets);
        self.card_universals.truncate(m.card_universals);
        self.card_ranges.truncate(m.card_ranges);
        self.card_max0_roles.truncate(m.card_max0_roles);
        self.inner_bytes = m.inner_bytes;
    }

    fn push_disjoint(&mut self, es: Vec<Ex>) {
        self.inner_bytes = self
            .inner_bytes
            .saturating_add(24 + es.capacity().saturating_mul(4));
        self.disjoint.push(es);
    }

    fn push_chain(&mut self, rs: Vec<Role>, s: Role) {
        self.inner_bytes = self
            .inner_bytes
            .saturating_add(32 + rs.capacity().saturating_mul(4));
        self.chains.push((rs, s));
    }

    fn push_clause(&mut self, body: Vec<Ex>, head: Vec<Ex>) {
        self.inner_bytes = self.inner_bytes.saturating_add(
            48 + body
                .capacity()
                .saturating_add(head.capacity())
                .saturating_mul(4),
        );
        self.clauses.push((body, head));
    }

    fn push_ne(&mut self, m: Ex, es: Vec<Ex>) {
        self.inner_bytes = self
            .inner_bytes
            .saturating_add(32 + es.capacity().saturating_mul(4));
        self.ne.push((m, es));
    }

    fn push_lazy(&mut self, ax: LazyAx) {
        self.inner_bytes = self
            .inner_bytes
            .saturating_add(ax.4.capacity().saturating_mul(4));
        self.lazy.push(ax);
    }

    fn push_rdis(&mut self, g: RoleDisjointGroup) {
        self.inner_bytes = self.inner_bytes.saturating_add(
            g.capacity()
                .saturating_mul(std::mem::size_of::<(Role, bool)>()),
        );
        self.rdis.push(g);
    }

    fn push_card_premise(&mut self, p: CardPremise) {
        self.inner_bytes = self.inner_bytes.saturating_add(p.filler.bytes());
        self.card_premises.push(p);
    }

    fn push_card_target(&mut self, t: CardTarget) {
        self.inner_bytes = self
            .inner_bytes
            .saturating_add(t.query.filler().bytes())
            .saturating_add(t.head.capacity().saturating_mul(4));
        self.card_targets.push(t);
    }

    fn push_card_universal(&mut self, holder: Ex, role: Role, forbidden: FillerExpr) {
        self.inner_bytes = self.inner_bytes.saturating_add(forbidden.bytes());
        self.card_universals.push((holder, role, forbidden));
    }

    fn push_card_range(&mut self, role: Role, filler: FillerExpr) {
        self.inner_bytes = self.inner_bytes.saturating_add(filler.bytes());
        self.card_ranges.push((role, filler));
    }

    fn flat_bytes(&self) -> usize {
        self.subs.capacity() * 8
            + self.disjoint.capacity() * 24
            + self.ranges.capacity() * 8
            + self.role_subs.capacity() * 8
            + self.chains.capacity() * 32
            + self.clauses.capacity() * 48
            + self.atmost.capacity() * 16
            + self.rdis.capacity() * std::mem::size_of::<RoleDisjointGroup>()
            + self.irreflexive.capacity() * 4
            + self.reflexive.capacity() * 4
            + self.ne.capacity() * 32
            + self.lazy.capacity() * std::mem::size_of::<LazyAx>()
            + self.least.capacity() * 20
            + self.dt_ranges.capacity() * 8
            + self.functional.capacity() * 4
            + self.dt_disjoint.capacity() * 8
            + self.card_premises.capacity() * std::mem::size_of::<CardPremise>()
            + self.card_targets.capacity() * std::mem::size_of::<CardTarget>()
            + self.card_universals.capacity() * std::mem::size_of::<(Ex, Role, FillerExpr)>()
            + self.card_ranges.capacity() * std::mem::size_of::<(Role, FillerExpr)>()
            + self.card_max0_roles.capacity() * std::mem::size_of::<Role>()
    }

    fn bytes_fast(&self) -> usize {
        self.flat_bytes().saturating_add(self.inner_bytes)
    }

    fn extend_overlap_bytes(&self, o: &Out) -> Option<usize> {
        let mut total = 0usize;
        let mut add = |g: Option<usize>| -> Option<()> {
            total = total.checked_add(g?)?;
            Some(())
        };
        add(vec_grow_for(&self.subs, o.subs.len()))?;
        add(vec_grow_for(&self.disjoint, o.disjoint.len()))?;
        add(vec_grow_for(&self.ranges, o.ranges.len()))?;
        add(vec_grow_for(&self.role_subs, o.role_subs.len()))?;
        add(vec_grow_for(&self.chains, o.chains.len()))?;
        add(vec_grow_for(&self.clauses, o.clauses.len()))?;
        add(vec_grow_for(&self.atmost, o.atmost.len()))?;
        if !o.rdis.is_empty() && (!self.rdis.is_empty() || self.rdis.capacity() > 0) {
            add(vec_grow_for(&self.rdis, o.rdis.len()))?;
        }
        add(vec_grow_for(&self.irreflexive, o.irreflexive.len()))?;
        add(vec_grow_for(&self.reflexive, o.reflexive.len()))?;
        add(vec_grow_for(&self.ne, o.ne.len()))?;
        add(vec_grow_for(&self.lazy, o.lazy.len()))?;
        add(vec_grow_for(&self.least, o.least.len()))?;
        add(vec_grow_for(&self.dt_ranges, o.dt_ranges.len()))?;
        add(vec_grow_for(&self.functional, o.functional.len()))?;
        if !o.dt_disjoint.is_empty()
            && (!self.dt_disjoint.is_empty() || self.dt_disjoint.capacity() > 0)
        {
            add(vec_grow_for(&self.dt_disjoint, o.dt_disjoint.len()))?;
        }
        add(vec_grow_for(&self.card_premises, o.card_premises.len()))?;
        add(vec_grow_for(&self.card_targets, o.card_targets.len()))?;
        add(vec_grow_for(&self.card_universals, o.card_universals.len()))?;
        add(vec_grow_for(&self.card_ranges, o.card_ranges.len()))?;
        add(vec_grow_for(&self.card_max0_roles, o.card_max0_roles.len()))?;
        Some(total)
    }

    #[cfg(test)]
    fn bytes(&self) -> usize {
        self.bytes_poll(&mut |_| Ok::<(), std::convert::Infallible>(()))
            .unwrap_or_else(|e| match e {})
    }

    fn bytes_poll<E>(&self, tick: &mut impl FnMut(usize) -> Result<(), E>) -> Result<usize, E> {
        let mut total = self.flat_bytes();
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
        for g in &self.rdis {
            tick(1)?;
            total = total.saturating_add(g.capacity() * std::mem::size_of::<(Role, bool)>());
        }
        for p in &self.card_premises {
            tick(1)?;
            total = total.saturating_add(p.filler.bytes());
        }
        for t in &self.card_targets {
            tick(1)?;
            total = total
                .saturating_add(t.query.filler().bytes())
                .saturating_add(t.head.capacity() * 4);
        }
        for (_, _, expr) in &self.card_universals {
            tick(1)?;
            total = total.saturating_add(expr.bytes());
        }
        for (_, expr) in &self.card_ranges {
            tick(1)?;
            total = total.saturating_add(expr.bytes());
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
        self.card_premises.extend(o.card_premises);
        self.card_targets.extend(o.card_targets);
        self.card_universals.extend(o.card_universals);
        self.card_ranges.extend(o.card_ranges);
        self.card_max0_roles.extend(o.card_max0_roles);
        self.inner_bytes = self.inner_bytes.saturating_add(o.inner_bytes);
    }
}

/// Polling interval in normalization class-expression and axiom walks.
const NORM_POLL: usize = 256;

fn poll_work(work: &mut usize, n: usize, stop: &dyn Fn() -> bool) -> Result<(), Halt> {
    *work = work.saturating_add(n);
    if *work >= NORM_POLL {
        *work %= NORM_POLL;
        if stop() {
            return Err(Halt::Stopped);
        }
    }
    Ok(())
}

fn poll_step(work: &mut usize, stop: &dyn Fn() -> bool) -> Result<(), Halt> {
    poll_work(work, 1, stop)
}

/// Borrowed right-hand operand during inclusion flattening, avoiding cloning
/// `ClassExpression` subtrees when moving duals across the implication.
#[derive(Clone, Copy)]
enum SubRhs<'e> {
    Expr(&'e ClassExpression),
    Dual(&'e ClassExpression),
    MinCard(
        u32,
        &'e ObjectPropertyExpression,
        Option<&'e ClassExpression>,
    ),
}

/// Interner for exact filler concept atoms used by algebraic cardinality reasoning.
#[derive(Default)]
struct CardAtomInterner {
    ex_to_atom: FxHashMap<Ex, u32>,
    expr_to_atom: FxHashMap<ClassExpression, u32>,
    atom_to_ex: Vec<Option<Ex>>,
    nominal_atoms: Vec<u32>,
    opaque_bytes: usize,
}

impl CardAtomInterner {
    fn bytes(&self) -> usize {
        super::dl_card::hash_table_bytes(self.ex_to_atom.capacity(), size_of::<(Ex, u32)>())
            .saturating_add(super::dl_card::hash_table_bytes(
                self.expr_to_atom.capacity(),
                size_of::<(ClassExpression, u32)>(),
            ))
            .saturating_add(
                self.atom_to_ex
                    .capacity()
                    .saturating_mul(size_of::<Option<Ex>>()),
            )
            .saturating_add(
                self.nominal_atoms
                    .capacity()
                    .saturating_mul(size_of::<u32>()),
            )
            .saturating_add(self.opaque_bytes)
    }

    fn intern_ex(
        &mut self,
        it: &Interner,
        ex: Ex,
        admit: &mut impl FnMut(&Interner, usize) -> Result<(), Why>,
    ) -> Result<u32, Why> {
        if let Some(&id) = self.ex_to_atom.get(&ex) {
            return Ok(id);
        }
        let grow = vec_grow_for(&self.atom_to_ex, 1).unwrap_or(usize::MAX);
        let map_extra = if self.ex_to_atom.len() == self.ex_to_atom.capacity() {
            super::dl_card::hash_table_bytes(
                self.ex_to_atom.capacity().saturating_mul(2).max(4),
                size_of::<(Ex, u32)>(),
            )
        } else {
            0
        };
        admit(it, grow.saturating_add(map_extra))?;
        let id = self.atom_to_ex.len() as u32;
        self.atom_to_ex.push(Some(ex));
        self.ex_to_atom.insert(ex, id);
        Ok(id)
    }

    fn intern_nominal(
        &mut self,
        it: &Interner,
        ex: Ex,
        admit: &mut impl FnMut(&Interner, usize) -> Result<(), Why>,
    ) -> Result<u32, Why> {
        let already = self.ex_to_atom.contains_key(&ex);
        let id = self.intern_ex(it, ex, admit)?;
        if !already || !self.nominal_atoms.contains(&id) {
            let grow = vec_grow_for(&self.nominal_atoms, 1).unwrap_or(usize::MAX);
            admit(it, grow)?;
            self.nominal_atoms.push(id);
        }
        Ok(id)
    }

    fn intern_opaque(
        &mut self,
        it: &Interner,
        expr: &ClassExpression,
        admit: &mut impl FnMut(&Interner, usize) -> Result<(), Why>,
    ) -> Result<u32, Why> {
        if let Some(&id) = self.expr_to_atom.get(expr) {
            return Ok(id);
        }
        let ce_bytes = super::dl_reduce::ce_retained_bytes(expr);
        let grow = vec_grow_for(&self.atom_to_ex, 1).unwrap_or(usize::MAX);
        let map_extra = if self.expr_to_atom.len() == self.expr_to_atom.capacity() {
            super::dl_card::hash_table_bytes(
                self.expr_to_atom.capacity().saturating_mul(2).max(4),
                size_of::<(ClassExpression, u32)>(),
            )
        } else {
            0
        };
        admit(it, ce_bytes.saturating_add(grow).saturating_add(map_extra))?;
        let id = self.atom_to_ex.len() as u32;
        self.atom_to_ex.push(None);
        self.expr_to_atom.insert(expr.clone(), id);
        self.opaque_bytes = self.opaque_bytes.saturating_add(ce_bytes);
        Ok(id)
    }

    fn lower_filler(
        &mut self,
        it: &mut Interner,
        rooted: bool,
        c: Option<&ClassExpression>,
        depth: usize,
        admit: &mut impl FnMut(&Interner, usize) -> Result<(), Why>,
    ) -> Result<FillerExpr, Why> {
        let Some(c) = c else {
            return Ok(FillerExpr::Top);
        };
        self.lower_expr(it, rooted, c, depth, admit)
    }

    fn lower_expr(
        &mut self,
        it: &mut Interner,
        rooted: bool,
        c: &ClassExpression,
        depth: usize,
        admit: &mut impl FnMut(&Interner, usize) -> Result<(), Why>,
    ) -> Result<FillerExpr, Why> {
        if depth > 64 {
            return Ok(FillerExpr::Atom(self.intern_opaque(it, c, admit)?));
        }
        use ClassExpression as C;
        match c {
            C::Class(cls) => match cls.as_str() {
                vocab::OWL_THING => Ok(FillerExpr::Top),
                vocab::OWL_NOTHING => Ok(FillerExpr::Bot),
                _ => {
                    let ex = it.class(cls);
                    Ok(FillerExpr::Atom(self.intern_ex(it, ex, admit)?))
                }
            },
            C::ObjectComplementOf(inner) => {
                let sub = self.lower_expr(it, rooted, inner, depth + 1, admit)?;
                admit(it, size_of::<FillerExpr>())?;
                Ok(FillerExpr::not(sub))
            }
            C::ObjectIntersectionOf(cs) => {
                admit(
                    it,
                    cs.len()
                        .saturating_mul(size_of::<FillerExpr>())
                        .saturating_mul(2),
                )?;
                let mut parts = Vec::with_capacity(cs.len());
                for x in cs {
                    parts.push(self.lower_expr(it, rooted, x, depth + 1, admit)?);
                }
                Ok(FillerExpr::and(parts))
            }
            C::ObjectUnionOf(cs) => {
                admit(
                    it,
                    cs.len()
                        .saturating_mul(size_of::<FillerExpr>())
                        .saturating_mul(2),
                )?;
                let mut parts = Vec::with_capacity(cs.len());
                for x in cs {
                    parts.push(self.lower_expr(it, rooted, x, depth + 1, admit)?);
                }
                Ok(FillerExpr::or(parts))
            }
            C::ObjectOneOf(is) if rooted => {
                if is.is_empty() {
                    return Ok(FillerExpr::Bot);
                }
                admit(
                    it,
                    is.len()
                        .saturating_mul(size_of::<FillerExpr>())
                        .saturating_mul(2),
                )?;
                let mut parts = Vec::with_capacity(is.len());
                for ind in is {
                    let ex = it.individual(ind);
                    let aid = self.intern_nominal(it, ex, admit)?;
                    parts.push(FillerExpr::Atom(aid));
                }
                Ok(FillerExpr::or(parts))
            }
            C::ObjectMinCardinality(0, ..) => Ok(FillerExpr::Top),
            other => Ok(FillerExpr::Atom(self.intern_opaque(it, other, admit)?)),
        }
    }
}

/// The most individuals of an enumerated range that [`ValueRanges`] distributes over.
const MAX_VALUE_CASES: usize = 8;

/// Item 1705: what a rooted run that counts reads from its functional object properties.
/// A property declared functional makes every maximum of one or more over it hold of
/// every element. When its asserted range is also a finite enumeration, an unqualified
/// existential restriction over it has the models of the disjunction of its value
/// restrictions, since every value lies in the range. The functional property axiom,
/// the range and the enumeration stay among the run's axioms, so each rewriting
/// replaces an expression by one that those axioms make equivalent.
#[derive(Default)]
struct ValueRanges {
    /// the roles of the functional property axioms that the run took
    functional: FxHashSet<Role>,
    /// for such a role, the named individuals of its smallest enumerated range
    values: FxHashMap<Role, Vec<Individual>>,
    /// the heap bytes of both tables, which the normalization's budget holds
    bytes: usize,
}

type Values = std::collections::BTreeSet<Individual>;

/// Whether an enumeration is one that [`ValueRanges`] distributes over.
fn usable_values(is: &Values) -> bool {
    (1..=MAX_VALUE_CASES).contains(&is.len())
        && is.iter().all(|i| matches!(i, Individual::Named(_)))
}

/// The order by which [`ValueRanges`] picks one enumeration of several, the fewest
/// individuals first, so that the choice does not depend on the order of the axioms.
fn smaller_values(a: &Values, b: &Values) -> bool {
    (a.len(), a) < (b.len(), b)
}

/// Checks the budget before a push that would grow `v`, with `held` bytes beside it.
fn grow_checked<T>(
    v: &Vec<T>,
    held: usize,
    it: &Interner,
    budget: &mut super::horn::PairBudget<'_>,
) -> Result<(), Halt> {
    if v.len() == v.capacity() {
        let grow = vec_grow_for(v, 1).unwrap_or(usize::MAX);
        budget.check(it, held.saturating_add(grow))?;
    }
    Ok(())
}

/// A range of a functional role as [`ValueRanges::build`] finds it.
enum FoundRange<'e> {
    Values(&'e Values),
    Class(&'e str),
}

/// The bytes that a hash table of `entry` byte entries takes for `n` entries reserved in
/// one step, by the growth bound that the rooted stores admit their tables with. A
/// table's buckets are a power of two, so this is up to twice what `n` entries fill.
fn table_reserve_bytes(n: usize, entry: usize) -> usize {
    super::dl_clause::hash_table_grow_bound(0, 0, n, entry).unwrap_or(usize::MAX)
}

impl ValueRanges {
    /// Reads the taken functional property axioms from `all`, which holds the role
    /// axioms alone.
    fn functional(
        it: &Interner,
        all: &Out,
        budget: &mut super::horn::PairBudget<'_>,
        work: &mut usize,
        stop: &dyn Fn() -> bool,
    ) -> Result<ValueRanges, Halt> {
        use super::dl_clause::hash_table_bytes;
        let mut out = ValueRanges::default();
        if all.atmost.is_empty() {
            return Ok(out);
        }
        // a functional property is `⊤ ⊑ M` with `M ⊑ ≤1 r`, which the role pass adds
        // together
        budget.check(it, table_reserve_bytes(all.atmost.len(), size_of::<Role>()))?;
        out.functional.reserve(all.atmost.len());
        for (&(m, n, r, b), &sub) in all.atmost.iter().zip(&all.subs) {
            poll_step(work, stop)?;
            if n == 1 && b == TOP && sub == (TOP, m) {
                out.functional.insert(r);
            }
        }
        if out.functional.is_empty() {
            // no functional property, so the reserved table is released and nothing is held
            return Ok(ValueRanges::default());
        }
        out.bytes = hash_table_bytes(out.functional.capacity(), size_of::<Role>());
        Ok(out)
    }

    /// Reads the ranges of the functional roles from the axioms outside OWL 2 EL and
    /// from the normalized ranges of `ax`. A range is an enumeration when it is an
    /// `ObjectOneOf` or a class that an equivalence or an inclusion of `axioms` puts
    /// below one. Individuals are compared by name alone, so only one enumeration is
    /// used for a role and never an intersection of two, whose individuals can be equal.
    ///
    /// The run reports an axiom that its normalization does not take as excluded, and
    /// the value cases follow from the range and the enumeration, so both must be axioms
    /// that the run keeps. With `sources`, the read fills no table and marks each axiom
    /// that a value case could read, a range or an enumeration, which the caller then
    /// normalizes before the others. Without it, the read uses the axioms that `taken`
    /// marks and no other, and fills [`ValueRanges::values`].
    #[allow(clippy::too_many_arguments)]
    fn read<'e>(
        &mut self,
        axioms: &[&'e AxiomKind],
        taken: &[bool],
        mut sources: Option<&mut [bool]>,
        it: &'e Interner,
        ax: &Axioms,
        budget: &mut super::horn::PairBudget<'_>,
        work: &mut usize,
        stop: &dyn Fn() -> bool,
    ) -> Result<(), Halt> {
        use super::dl_clause::hash_table_bytes;
        use AxiomKind as K;
        use ClassExpression as C;
        let out = self;
        if out.functional.is_empty() {
            return Ok(());
        }
        let marking = sources.is_some();
        let known = |p: &ObjectPropertyExpression| {
            let name = p.named().clone();
            it.role_id(&match p {
                ObjectPropertyExpression::Property(_) => RoleName::Object(name),
                ObjectPropertyExpression::InverseOf(_) => RoleName::Inverse(name),
            })
        };
        let mut ranges: Vec<(Role, FoundRange<'e>)> = Vec::new();
        for (i, &k) in axioms.iter().enumerate() {
            poll_step(work, stop)?;
            if !marking && !taken[i] {
                continue;
            }
            if let K::ObjectPropertyRange(p, c) = k
                && let Some(r) = known(p)
                && out.functional.contains(&r)
            {
                let found = match c {
                    C::ObjectOneOf(is) if usable_values(is) => FoundRange::Values(is),
                    C::Class(d) => FoundRange::Class(d.as_str()),
                    _ => continue,
                };
                if let Some(marks) = sources.as_deref_mut() {
                    marks[i] = true;
                }
                grow_checked(&ranges, out.bytes, it, budget)?;
                ranges.push((r, found));
            }
        }
        for &(r, e) in &ax.ranges {
            poll_step(work, stop)?;
            if out.functional.contains(&r)
                && let Some(&Node::Class(id)) = it.nodes.get(e as usize)
                && let Some(d) = <[Class]>::get(&it.classes, id as usize)
            {
                grow_checked(&ranges, out.bytes, it, budget)?;
                ranges.push((r, FoundRange::Class(d.as_str())));
            }
        }
        if ranges.is_empty() {
            return Ok(());
        }
        let scratch = ranges
            .capacity()
            .saturating_mul(size_of::<(Role, FoundRange<'_>)>());
        // the enumerations of the classes that are such ranges, the smallest of each
        let classes = ranges
            .iter()
            .filter(|(_, r)| matches!(r, FoundRange::Class(_)))
            .count();
        let mut wanted: Vec<&'e str> = Vec::new();
        let mut enums: FxHashMap<&'e str, &'e Values> = FxHashMap::default();
        if classes != 0 {
            let need = classes
                .saturating_mul(size_of::<&str>())
                .saturating_add(table_reserve_bytes(classes, size_of::<(&str, &Values)>()));
            budget.check(it, out.bytes.saturating_add(scratch).saturating_add(need))?;
            wanted.reserve_exact(classes);
            for (_, r) in &ranges {
                if let FoundRange::Class(d) = r {
                    wanted.push(d);
                }
            }
            wanted.sort_unstable();
            wanted.dedup();
            enums.reserve(wanted.len());
            // whether the enumeration is one of a wanted class
            let mut note = |d: &Class, is: &'e Values| {
                if let Ok(k) = wanted.binary_search(&d.as_str())
                    && usable_values(is)
                {
                    let slot = enums.entry(wanted[k]).or_insert(is);
                    if smaller_values(is, slot) {
                        *slot = is;
                    }
                    true
                } else {
                    false
                }
            };
            for (i, &k) in axioms.iter().enumerate() {
                poll_step(work, stop)?;
                if !marking && !taken[i] {
                    continue;
                }
                let mut read = false;
                match k {
                    K::SubClassOf(C::Class(d), C::ObjectOneOf(is)) => read = note(d, is),
                    K::EquivalentClasses(cs) => {
                        for c in cs {
                            let C::ObjectOneOf(is) = c else { continue };
                            for d in cs {
                                poll_step(work, stop)?;
                                if let C::Class(d) = d {
                                    read |= note(d, is);
                                }
                            }
                        }
                    }
                    _ => {}
                }
                if read && let Some(marks) = sources.as_deref_mut() {
                    marks[i] = true;
                }
            }
        }
        if marking {
            return Ok(());
        }
        // each role's smallest enumeration, whatever order the axioms come in
        let held = out
            .bytes
            .saturating_add(scratch)
            .saturating_add(wanted.capacity().saturating_mul(size_of::<&str>()))
            .saturating_add(hash_table_bytes(
                enums.capacity(),
                size_of::<(&str, &Values)>(),
            ));
        let best_bytes = ranges.len().saturating_mul(size_of::<(Role, &Values)>());
        budget.check(it, held.saturating_add(best_bytes))?;
        let mut best: Vec<(Role, &'e Values)> = Vec::with_capacity(ranges.len());
        for (r, range) in &ranges {
            poll_step(work, stop)?;
            let is = match range {
                FoundRange::Values(is) => *is,
                FoundRange::Class(d) => match enums.get(d) {
                    Some(is) => *is,
                    None => continue,
                },
            };
            best.push((*r, is));
        }
        best.sort_unstable_by(|a, b| (a.0, a.1.len(), a.1).cmp(&(b.0, b.1.len(), b.1)));
        best.dedup_by_key(|e| e.0);
        // the table's buckets as its reservation makes them, and each role's values
        let entry = size_of::<(Role, Vec<Individual>)>();
        let mut owned = 0usize;
        for (_, is) in &best {
            poll_step(work, stop)?;
            owned = owned.saturating_add(is.len().saturating_mul(size_of::<Individual>()));
            for i in *is {
                owned = owned.saturating_add(super::dl_reduce::ind_retained_bytes(i));
            }
        }
        budget.check(
            it,
            held.saturating_add(best_bytes)
                .saturating_add(table_reserve_bytes(best.len(), entry))
                .saturating_add(owned),
        )?;
        out.values.reserve(best.len());
        for (r, is) in best {
            poll_step(work, stop)?;
            let mut values = Vec::with_capacity(is.len());
            values.extend(is.iter().cloned());
            out.values.insert(r, values);
        }
        out.bytes = out
            .bytes
            .saturating_add(hash_table_bytes(out.values.capacity(), entry))
            .saturating_add(owned);
        Ok(())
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
    /// whether a minimum of two or more gives each holder its own differing witness
    /// terms, as a rooted run does, in place of witness classes disjoint everywhere: a run
    /// without the root that counts a loop (item 1555)
    per_holder: bool,
    /// whether a minimum gets a name of its own, for [`number_order`]: a run that counts
    /// without the root and was asked for the order
    order: bool,
    /// whether the run's data properties are all the checker's, whose restrictions are
    /// atoms of the clauses (roadmap item 768)
    data: bool,
    /// When `Some`, records algebraic cardinality premises/targets and accepts large
    /// cardinality bounds (`n > MAX_MIN`) via compact algebraic encoding.
    card_atoms: Option<&'a mut CardAtomInterner>,
    /// the functional properties and their enumerated ranges, in the pass over the
    /// class axioms of a rooted run that counts (item 1705)
    values: Option<&'a ValueRanges>,
    /// whether binary `EquivalentClasses(C ObjectOneOf(a₁ … aₖ))` member assertions were
    /// already emitted on the EL path so Tier D normalizes only the residual `C ⊑ ObjectOneOf`
    split_named_one_of: bool,
    /// whether the global role schema `⊤ ⊑ ∀r.¬A ⊔ H` is normalized as `∃r.A ⊑ H`
    /// ([`Norm::role_guard`])
    role_schema: bool,
    budget: Option<&'a mut super::horn::PairBudget<'b>>,
    /// Live scratch buffer bytes held by enclosing normalization frames on the call stack.
    scratch_bytes: usize,
    stop: &'a dyn Fn() -> bool,
    work: &'a mut usize,
    halt: Option<Halt>,
}

#[cfg(test)]
thread_local! {
    static VALUE_CASES_TEST: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

/// Runs `f` with [`value_cases`] forced on or off on the current thread, for the
/// comparisons of the tests.
#[cfg(test)]
pub(crate) fn with_value_cases<R>(on: bool, f: impl FnOnce() -> R) -> R {
    struct Reset(Option<bool>);
    impl Drop for Reset {
        fn drop(&mut self) {
            VALUE_CASES_TEST.with(|c| c.set(self.0));
        }
    }
    let prev = VALUE_CASES_TEST.with(|c| c.replace(Some(on)));
    let _reset = Reset(prev);
    f()
}

/// Whether a rooted run that counts reads [`ValueRanges`] (F24, item 1705).
#[inline]
fn value_cases() -> bool {
    #[cfg(test)]
    if let Some(v) = VALUE_CASES_TEST.with(|c| c.get()) {
        return v;
    }
    true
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
        C::ObjectMinCardinality(n, _, f) => {
            ((!pos || rooted) && *n >= 2) || *n > MAX_MIN || sub(f, pos, t)?
        }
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

/// Whether an axiom needs counting, in a `rooted` run or not and with data attempts active
/// (`data`) or not. It reads the operands that the normalization reads, at their positions.
/// An equivalence of one class reads nothing. A class that occurs more than once in a
/// disjointness is read as `C ⊑ ⊥`, in a negative position, and the classes that occur once
/// are read in negative positions only when at least two of them remain. A disjoint union
/// reads its repeated classes as `C ⊑ ⊥` and the others in both positions. It allocates
/// nothing and calls `stop` every [`COUNTING_POLL_STEP`] visited nodes, giving
/// [`Halt::Stopped`] when `stop` holds.
#[cfg(test)]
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
#[cfg(test)]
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
    let r = it.object_role(named);
    let i = it
        .inverse_role_id(named)
        .unwrap_or_else(|| it.role(RoleName::Inverse(named.clone())));
    Ok(match p {
        ObjectPropertyExpression::Property(_) => r,
        ObjectPropertyExpression::InverseOf(_) => {
            *inverse = true;
            i
        }
    })
}

impl Norm<'_, '_> {
    fn poll(&mut self) -> Result<(), Why> {
        if let Err(h) = poll_step(self.work, self.stop) {
            self.halt = Some(h);
            return Err("cancelled");
        }
        Ok(())
    }

    fn is_bounded(&self) -> bool {
        self.budget.as_deref().is_some_and(|b| b.is_bounded())
    }

    fn alloc_vec<T>(&mut self, len: usize) -> Result<Vec<T>, Why> {
        let need = len.checked_mul(std::mem::size_of::<T>());
        if self.is_bounded() {
            self.check_budget(need)?;
        }
        let v = Vec::with_capacity(len);
        if self.is_bounded() {
            let actual = vec_bytes(&v);
            if actual != need {
                self.check_budget(actual)?;
            }
        }
        Ok(v)
    }

    fn admit_vec_grow<T>(
        &mut self,
        v: &Vec<T>,
        add: usize,
        live: Option<usize>,
    ) -> Result<(), Why> {
        if self.is_bounded() {
            let grow = vec_grow_for(v, add);
            if grow != Some(0) {
                self.check_budget(sum_bytes(&[live, grow]))?;
            }
        }
        Ok(())
    }

    fn split_multiset_checked<'e>(
        &mut self,
        ms: &'e Multiset<ClassExpression>,
    ) -> Result<(Vec<&'e ClassExpression>, Vec<&'e ClassExpression>), Why> {
        let mut unique: Vec<&'e ClassExpression> = Vec::new();
        let mut repeated: Vec<&'e ClassExpression> = Vec::new();
        let slice = ms.as_slice();
        let mut i = 0;
        while i < slice.len() {
            self.poll()?;
            let mut j = i + 1;
            while j < slice.len() && slice[j] == slice[i] {
                self.poll()?;
                j += 1;
            }
            let live = sum_bytes(&[vec_bytes(&unique), vec_bytes(&repeated)]);
            if j - i == 1 {
                self.admit_vec_grow(&unique, 1, live)?;
                unique.push(&slice[i]);
            } else {
                self.admit_vec_grow(&repeated, 1, live)?;
                repeated.push(&slice[i]);
            }
            i = j;
        }
        Ok((unique, repeated))
    }

    fn conj2_checked(&mut self, a: Ex, b: Ex) -> Result<Ex, Why> {
        if a == BOTTOM || b == BOTTOM {
            return Ok(BOTTOM);
        }
        if a == TOP {
            return Ok(b);
        }
        if b == TOP || a == b {
            return Ok(a);
        }
        self.node_checked(Node::Conj(a.min(b), a.max(b)), Some(0))
    }

    fn with_scratch<T>(
        &mut self,
        bytes: Option<usize>,
        f: impl FnOnce(&mut Self) -> Result<T, Why>,
    ) -> Result<T, Why> {
        let prev = self.scratch_bytes;
        let Some(next) = bytes.and_then(|b| prev.checked_add(b)) else {
            if self.is_bounded() {
                self.halt = Some(Halt::Memory(usize::MAX));
                return Err("memory limit");
            }
            return f(self);
        };
        self.scratch_bytes = next;
        let res = f(self);
        self.scratch_bytes = prev;
        res
    }

    fn check_budget(&mut self, extra: Option<usize>) -> Result<(), Why> {
        let Some(budget) = self.budget.as_deref_mut() else {
            return Ok(());
        };
        if !budget.is_bounded() {
            return Ok(());
        }
        let card_bytes = self
            .card_atoms
            .as_deref()
            .map_or(0, CardAtomInterner::bytes);
        let Some(extra) = extra
            .and_then(|e| self.scratch_bytes.checked_add(e))
            .and_then(|e| self.out.bytes_fast().checked_add(e))
            .and_then(|e| card_bytes.checked_add(e))
        else {
            self.halt = Some(Halt::Memory(usize::MAX));
            return Err("memory limit");
        };
        if let Err(h) = budget.check(self.it, extra) {
            self.halt = Some(h);
            return Err("memory limit");
        }
        Ok(())
    }

    fn fresh_class_checked(&mut self, temp_bytes: Option<usize>) -> Result<Ex, Why> {
        if self.is_bounded() {
            let growth = self
                .it
                .fresh_class_growth()
                .and_then(|g| g.checked_add(temp_bytes?));
            self.check_budget(growth)?;
        }
        Ok(self.it.fresh_class())
    }

    /// The nominal of `i`, whose growth of the interner the budget admits first.
    fn individual_checked(&mut self, i: &Individual, temp_bytes: Option<usize>) -> Result<Ex, Why> {
        if self.is_bounded() {
            let growth = self
                .it
                .individual_growth(i)
                .and_then(|g| g.checked_add(temp_bytes?));
            self.check_budget(growth)?;
        }
        Ok(self.it.individual(i))
    }

    fn node_checked(&mut self, node: Node, temp_bytes: Option<usize>) -> Result<Ex, Why> {
        if self.is_bounded() {
            let growth = self
                .it
                .node_growth_checked(&node)
                .and_then(|g| g.checked_add(temp_bytes?));
            self.check_budget(growth)?;
        }
        Ok(self.it.node(node))
    }

    fn conj_checked(&mut self, mut es: Vec<Ex>, temp_bytes: Option<usize>) -> Result<Ex, Why> {
        es.sort_unstable();
        es.dedup();
        es.retain(|&e| e != TOP);
        if es.contains(&BOTTOM) {
            return Ok(BOTTOM);
        }
        match es.len() {
            0 => Ok(TOP),
            1 => Ok(es[0]),
            _ => {
                let live_es = sum_bytes(&[vec_bytes(&es), temp_bytes]);
                let mut acc = es[0];
                for &e in &es[1..] {
                    self.poll()?;
                    if acc != e && self.is_bounded() {
                        let node = Node::Conj(acc.min(e), acc.max(e));
                        let growth = self
                            .it
                            .node_growth_checked(&node)
                            .and_then(|g| g.checked_add(live_es?));
                        self.check_budget(growth)?;
                    }
                    acc = self.it.conj(acc, e);
                }
                Ok(acc)
            }
        }
    }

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
        self.poll()?;
        if depth > 256 {
            return Err("class expressions nested too deeply");
        }
        let d = depth + 1;
        Ok(match c {
            C::Class(c) => self.it.class(c),
            C::ObjectIntersectionOf(cs) => {
                let mut es = self.alloc_vec(cs.len())?;
                let es_bytes = vec_bytes(&es);
                self.with_scratch(es_bytes, |this| {
                    for c in cs {
                        es.push(this.pos(c, d)?);
                    }
                    Ok(())
                })?;
                self.conj_checked(es, Some(0))?
            }
            C::ObjectUnionOf(cs) => {
                let mut es: Vec<Ex> = self.alloc_vec(cs.len())?;
                let es_bytes = vec_bytes(&es);
                self.with_scratch(es_bytes, |this| {
                    for c in cs {
                        es.push(this.pos(c, d)?);
                    }
                    Ok(())
                })?;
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
                        let x = self.fresh_class_checked(vec_bytes(&es))?;
                        let clause_grow = sum_bytes(&[
                            vec_grow_for(&self.out.clauses, 1),
                            Some(48),
                            Some(std::mem::size_of::<Ex>()),
                            vec_bytes(&es),
                        ]);
                        self.check_budget(clause_grow)?;
                        self.out.push_clause(vec![x], es);
                        x
                    }
                }
            }
            C::ObjectComplementOf(f) => self.not(f, d)?,
            C::ObjectSomeValuesFrom(p, f) => self.some(p, f, d)?,
            C::ObjectAllValuesFrom(p, orig_f) => {
                let r = self.role(p)?;
                let f = self.pos(orig_f, d)?;
                if f == TOP {
                    TOP
                } else {
                    let node = self.node_checked(Node::Forall(r, f), Some(0))?;
                    if let Some(filler) = self.lower_card_filler(Some(orig_f))? {
                        let forbidden = FillerExpr::not(filler);
                        self.record_card_universal(node, r, forbidden)?;
                    }
                    node
                }
            }
            C::ObjectMinCardinality(n, p, f) => self.pos_min_card_at(*n, p, f.as_deref(), d)?,
            C::ObjectMaxCardinality(n, p, f) => self.pos_max_card_at(*n, p, f.as_deref(), d)?,
            C::ObjectExactCardinality(0, p, f) => self.pos_max_card_at(0, p, f.as_deref(), d)?,
            C::ObjectExactCardinality(n, p, f) if self.counting => {
                let lo = self.pos_min_card(*n, p, f.as_deref(), d)?;
                let hi = self.pos_max_card(*n, p, f.as_deref(), d)?;
                self.conj2_checked(lo, hi)?
            }
            C::ObjectExactCardinality(..) => {
                return Err("a maximum cardinality above zero in a positive position");
            }
            C::ObjectOneOf(is) if self.rooted => {
                let mut es = self.singletons(is)?;
                match es.len() {
                    0 => BOTTOM,
                    1 => es[0],
                    _ => {
                        let x = self.fresh_class_checked(vec_bytes(&es))?;
                        es.sort_unstable();
                        let clause_grow = sum_bytes(&[
                            vec_grow_for(&self.out.clauses, 1),
                            Some(48),
                            Some(std::mem::size_of::<Ex>()),
                            vec_bytes(&es),
                        ]);
                        self.check_budget(clause_grow)?;
                        self.out.push_clause(vec![x], es);
                        x
                    }
                }
            }
            C::ObjectHasValue(p, i) if self.rooted => {
                let r = self.role(p)?;
                let n = self.it.individual(i);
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

    fn pos_min_card(
        &mut self,
        n: u32,
        p: &ObjectPropertyExpression,
        f: Option<&ClassExpression>,
        depth: usize,
    ) -> Result<Ex, Why> {
        self.poll()?;
        if depth > 256 {
            return Err("class expressions nested too deeply");
        }
        self.pos_min_card_at(n, p, f, depth + 1)
    }

    fn pos_min_card_at(
        &mut self,
        n: u32,
        p: &ObjectPropertyExpression,
        f: Option<&ClassExpression>,
        d: usize,
    ) -> Result<Ex, Why> {
        if n == 0 {
            return Ok(TOP);
        }
        // Compact minimum cardinalities (`n > MAX_MIN`) always require a simple role in OWL 2 DL,
        // even when the ontology has no upper bounds and `self.counting` is false.
        if n > MAX_MIN {
            let r = self.role(p)?;
            self.check_budget(vec_grow_for(&self.out.card_max0_roles, 1))?;
            self.out.card_max0_roles.push(r);
        }
        if self.counting && n >= 2 {
            return self.at_least(n, p, f, d);
        }
        // `A ⊑ ≥2 r.{o}` makes A empty, which the existential restriction would lose
        if self.rooted && n >= 2 {
            return Err("a minimum cardinality above one with individuals and no counting");
        }
        match f {
            Some(f) => self.some(p, f, d),
            None => {
                let r = self.role(p)?;
                self.poll()?;
                if d > 256 {
                    return Err("class expressions nested too deeply");
                }
                if let Some(cases) = self.value_cases(r)? {
                    return Ok(cases);
                }
                Ok(self.it.node(Node::Exist(r, TOP)))
            }
        }
    }

    /// Item 1705: `∃r.⊤` in a positive position, for a functional role whose range is an
    /// enumeration, as the disjunction of the value restrictions `∃r.{c}` over the
    /// enumeration's individuals. The range puts every r-value among them, so the two
    /// expressions have the same extension in every model of the run's axioms. Each
    /// value restriction then gives the rooted counting rules a direct edge to its
    /// constant in place of a successor term whose equalities with the constants they
    /// would derive.
    fn value_cases(&mut self, r: Role) -> Result<Option<Ex>, Why> {
        let Some(is) = self.values.and_then(|v| v.values.get(&r)) else {
            return Ok(None);
        };
        let mut es: Vec<Ex> = self.alloc_vec(is.len())?;
        let es_bytes = vec_bytes(&es);
        for i in is {
            self.poll()?;
            let n = self.individual_checked(i, es_bytes)?;
            es.push(self.node_checked(Node::Exist(r, n), es_bytes)?);
        }
        es.sort_unstable();
        es.dedup();
        Ok(Some(match es.len() {
            0 => BOTTOM,
            1 => es[0],
            _ => {
                let x = self.fresh_class_checked(vec_bytes(&es))?;
                let clause_grow = sum_bytes(&[
                    vec_grow_for(&self.out.clauses, 1),
                    Some(48),
                    Some(std::mem::size_of::<Ex>()),
                    vec_bytes(&es),
                ]);
                self.check_budget(clause_grow)?;
                self.out.push_clause(vec![x], es);
                x
            }
        }))
    }

    fn pos_max_card(
        &mut self,
        n: u32,
        p: &ObjectPropertyExpression,
        f: Option<&ClassExpression>,
        depth: usize,
    ) -> Result<Ex, Why> {
        self.poll()?;
        if depth > 256 {
            return Err("class expressions nested too deeply");
        }
        self.pos_max_card_at(n, p, f, depth + 1)
    }

    fn pos_max_card_at(
        &mut self,
        n: u32,
        p: &ObjectPropertyExpression,
        f: Option<&ClassExpression>,
        d: usize,
    ) -> Result<Ex, Why> {
        if n == 0 {
            // ≤0 r.F is ∀r.¬F; also requires `r` to be simple in OWL 2 DL.
            let r = self.role(p)?;
            let nf = match f {
                Some(f) => self.not(f, d)?,
                None => BOTTOM,
            };
            if self.card_atoms.is_some() {
                self.check_budget(vec_grow_for(&self.out.card_max0_roles, 1))?;
                self.out.card_max0_roles.push(r);
            }
            return Ok(if nf == TOP {
                TOP
            } else {
                let node = self.node_checked(Node::Forall(r, nf), Some(0))?;
                if let Some(forbidden) = self.lower_card_filler(f)? {
                    self.record_card_universal(node, r, forbidden)?;
                }
                node
            });
        }
        if self.counting {
            // M ⊑ ≤n r.B with F ⊑ B, B the negative form of F or its name
            let r = self.role(p)?;
            // item 1705: the functional property axiom of r already bounds every
            // element, whatever the filler
            if self.values.is_some_and(|v| v.functional.contains(&r)) {
                return Ok(TOP);
            }
            let b = self.qualifier(f, d)?;
            return Ok(if b == BOTTOM {
                TOP
            } else {
                let m = self.fresh_class_checked(Some(0))?;
                self.check_budget(vec_grow_for(&self.out.atmost, 1))?;
                self.out.atmost.push((m, n, r, b));
                self.record_card_premise(m, r, f, CardKind::Max, u64::from(n))?;
                m
            });
        }
        Err("a maximum cardinality above zero in a positive position")
    }

    fn lower_card_filler(
        &mut self,
        f: Option<&ClassExpression>,
    ) -> Result<Option<FillerExpr>, Why> {
        let Some(atoms) = self.card_atoms.as_deref_mut() else {
            return Ok(None);
        };
        let rooted = self.rooted;
        let scratch = self.scratch_bytes;
        let out_bytes = self.out.bytes_fast();
        let base_card_bytes = atoms.bytes();
        let it = &mut *self.it;
        let mut budget = self.budget.as_deref_mut();
        let halt = &mut self.halt;
        let mut admit = |interner: &Interner, extra: usize| -> Result<(), Why> {
            let Some(b) = budget.as_deref_mut() else {
                return Ok(());
            };
            if !b.is_bounded() {
                return Ok(());
            }
            let Some(total) = scratch
                .checked_add(out_bytes)
                .and_then(|s| s.checked_add(base_card_bytes))
                .and_then(|s| s.checked_add(extra))
            else {
                *halt = Some(Halt::Memory(usize::MAX));
                return Err("memory limit");
            };
            if let Err(h) = b.check(interner, total) {
                *halt = Some(h);
                return Err("memory limit");
            }
            Ok(())
        };
        let expr = atoms.lower_filler(it, rooted, f, 0, &mut admit)?;
        Ok(Some(expr))
    }

    fn record_card_universal(
        &mut self,
        holder: Ex,
        role: Role,
        forbidden: FillerExpr,
    ) -> Result<(), Why> {
        if self.card_atoms.is_none() || forbidden == FillerExpr::Bot {
            return Ok(());
        }
        let extra = sum_bytes(&[
            vec_grow_for(&self.out.card_universals, 1),
            Some(forbidden.bytes()),
        ]);
        self.check_budget(extra)?;
        self.out.push_card_universal(holder, role, forbidden);
        Ok(())
    }

    fn record_card_range(&mut self, role: Role, filler: FillerExpr) -> Result<(), Why> {
        if self.card_atoms.is_none() || filler == FillerExpr::Top {
            return Ok(());
        }
        let extra = sum_bytes(&[vec_grow_for(&self.out.card_ranges, 1), Some(filler.bytes())]);
        self.check_budget(extra)?;
        self.out.push_card_range(role, filler);
        Ok(())
    }

    fn record_card_premise(
        &mut self,
        holder: Ex,
        role: Role,
        f: Option<&ClassExpression>,
        kind: CardKind,
        n: u64,
    ) -> Result<(), Why> {
        let Some(filler) = self.lower_card_filler(f)? else {
            return Ok(());
        };
        let extra = sum_bytes(&[
            vec_grow_for(&self.out.card_premises, 1),
            Some(filler.bytes()),
        ]);
        self.check_budget(extra)?;
        self.out.push_card_premise(CardPremise {
            holder,
            role,
            filler,
            kind,
            n,
        });
        Ok(())
    }

    fn record_card_target(
        &mut self,
        guard: Option<Ex>,
        query: CardQuery,
        head: Vec<Ex>,
    ) -> Result<(), Why> {
        if self.card_atoms.is_none() || head.is_empty() {
            return Ok(());
        }
        let extra = sum_bytes(&[
            vec_grow_for(&self.out.card_targets, 1),
            Some(query.filler().bytes()),
            vec_bytes(&head),
        ]);
        self.check_budget(extra)?;
        self.out.push_card_target(CardTarget { guard, query, head });
        Ok(())
    }

    fn rhs_dual_query(&mut self, item: SubRhs<'_>) -> Result<Option<CardQuery>, Why> {
        if self.card_atoms.is_none() || !self.counting {
            return Ok(None);
        }
        use ClassExpression as C;
        Ok(match item {
            SubRhs::Dual(C::ObjectMaxCardinality(n, p, f)) => {
                let r = self.role(p)?;
                self.lower_card_filler(f.as_deref())?
                    .map(|filler| CardQuery::AtMost {
                        role: r,
                        filler,
                        n: u64::from(*n),
                    })
            }
            SubRhs::Dual(C::ObjectMinCardinality(n, p, f)) if *n >= 2 => {
                let r = self.role(p)?;
                self.lower_card_filler(f.as_deref())?
                    .map(|filler| CardQuery::AtLeast {
                        role: r,
                        filler,
                        n: u64::from(*n),
                    })
            }
            SubRhs::Dual(C::ObjectAllValuesFrom(p, f)) => {
                let r = self.role(p)?;
                self.lower_card_filler(Some(f))?
                    .map(|filler| CardQuery::AtMost {
                        role: r,
                        filler: FillerExpr::not(filler),
                        n: 0,
                    })
            }
            SubRhs::MinCard(n1, p, f) if n1 >= 1 => {
                let r = self.role(p)?;
                self.lower_card_filler(f)?.map(|filler| CardQuery::AtMost {
                    role: r,
                    filler,
                    n: u64::from(n1 - 1),
                })
            }
            _ => None,
        })
    }

    fn pos_rhs(&mut self, rhs: SubRhs<'_>, d: usize) -> Result<Ex, Why> {
        match rhs {
            SubRhs::Expr(c) => self.pos(c, d),
            SubRhs::Dual(c) => self.pos_dual(c, d),
            SubRhs::MinCard(n, p, f) => self.pos_min_card(n, p, f, d),
        }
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
        let mut es = self.alloc_vec(is.len())?;
        for i in is {
            self.poll()?;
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
        if f == TOP
            && let Some(cases) = self.value_cases(r)?
        {
            return Ok(cases);
        }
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
        self.poll()?;
        if n > MAX_MIN {
            if self.card_atoms.is_none() {
                return Err("a minimum cardinality above 64");
            }
            // Compact algebraic encoding: 1 holder + 1 existential witness (O(1) in `n`)
            // plus an exact algebraic cardinality premise `holder ⊑ ≥n r.F`.
            let r = self.role(p)?;
            let fill = match f {
                Some(f) => self.pos(f, d)?,
                None => TOP,
            };
            if fill == BOTTOM {
                return Ok(BOTTOM);
            }
            let g = self.fresh_class_checked(Some(0))?;
            let e = self.node_checked(Node::Exist(r, fill), Some(0))?;
            self.check_budget(vec_grow_for(&self.out.subs, 1))?;
            self.out.subs.push((g, e));
            self.record_card_premise(g, r, f, CardKind::Min, u64::from(n))?;
            return Ok(g);
        }
        let r = self.role(p)?;
        let fill = match f {
            Some(f) => self.pos(f, d)?,
            None => TOP,
        };
        if fill == BOTTOM {
            return Ok(BOTTOM);
        }
        let count = n as usize;
        let per_holder = self.rooted || self.per_holder;
        // Pre-admit temporary witness vectors and witness-family output entries before
        // allocating any fillers or existential nodes.
        if self.is_bounded() {
            let witness_vec = count.checked_mul(std::mem::size_of::<Ex>());
            let scratch = witness_vec.and_then(|v| v.checked_mul(2));
            let subs_add = if fill != TOP {
                count.checked_add(1)
            } else if per_holder || self.order {
                Some(1)
            } else {
                Some(0)
            };
            let subs_grow = subs_add.and_then(|k| vec_grow_for(&self.out.subs, k));
            let out_grow = if per_holder {
                vec_grow_for(&self.out.ne, 1)
                    .and_then(|g| g.checked_add(32))
                    .and_then(|g| g.checked_add(witness_vec?))
            } else {
                let disj = vec_grow_for(&self.out.disjoint, 1)
                    .and_then(|g| g.checked_add(24))
                    .and_then(|g| g.checked_add(witness_vec?));
                let least = if self.order {
                    vec_grow_for(&self.out.least, 1)
                } else {
                    Some(0)
                };
                disj.and_then(|dg| dg.checked_add(least?))
            };
            let extra = scratch
                .and_then(|s| s.checked_add(subs_grow?))
                .and_then(|s| s.checked_add(out_grow?));
            self.check_budget(extra)?;
        }
        let mut bs = if per_holder {
            Vec::new()
        } else {
            Vec::with_capacity(count)
        };
        let mut es = Vec::with_capacity(count);
        let temp_bytes = sum_bytes(&[vec_bytes(&bs), vec_bytes(&es)]);
        for _ in 0..n {
            self.poll()?;
            let b = self.fresh_class_checked(temp_bytes)?;
            if fill != TOP {
                self.check_budget(sum_bytes(&[vec_grow_for(&self.out.subs, 1), temp_bytes]))?;
                self.out.subs.push((b, fill));
            }
            if !per_holder {
                bs.push(b);
            }
            let e = self.node_checked(Node::Exist(r, b), temp_bytes)?;
            es.push(e);
        }
        if per_holder {
            // fillers disjoint everywhere are unsound once a nominal can merge them, or
            // once a holder can be its own neighbour, so the successor terms differ
            // instead, under a holder of their own (item 1555 without the root)
            let m = self.fresh_class_checked(temp_bytes)?;
            let clone_bytes = es.len().checked_mul(std::mem::size_of::<Ex>());
            self.check_budget(sum_bytes(&[temp_bytes, clone_bytes]))?;
            let all = self.conj_checked(es.clone(), temp_bytes)?;
            self.check_budget(sum_bytes(&[
                vec_grow_for(&self.out.subs, 1),
                vec_grow_for(&self.out.ne, 1),
                Some(32),
                temp_bytes,
            ]))?;
            self.out.subs.push((m, all));
            self.out.push_ne(m, es);
            self.record_card_premise(m, r, f, CardKind::Min, u64::from(n))?;
            return Ok(m);
        }
        self.out.witnesses |= n >= 2;
        self.check_budget(sum_bytes(&[
            vec_grow_for(&self.out.disjoint, 1),
            Some(24),
            temp_bytes,
        ]))?;
        self.out.push_disjoint(bs);
        let h = self.conj_checked(es, Some(0))?;
        if !self.order {
            self.record_card_premise(h, r, f, CardKind::Min, u64::from(n))?;
            return Ok(h);
        }
        // a name of the minimum's own, which no rule builds from the witnesses, so that
        // it holds only where an axiom states the minimum
        let g = self.fresh_class_checked(Some(0))?;
        self.check_budget(
            vec_grow_for(&self.out.subs, 1)
                .and_then(|g| g.checked_add(vec_grow_for(&self.out.least, 1)?)),
        )?;
        self.out.subs.push((g, h));
        self.out.least.push((g, h, n, r, fill));
        self.record_card_premise(g, r, f, CardKind::Min, u64::from(n))?;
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
        self.poll()?;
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
                let mut moved_count = 0usize;
                let mut plain_count = 0usize;
                for c in cs {
                    self.poll()?;
                    if self.has_dual(c) {
                        moved_count += 1;
                    } else {
                        plain_count += 1;
                    }
                }
                if moved_count == 0 || plain_count == 0 {
                    let mut es = self.alloc_vec(cs.len())?;
                    let es_bytes = vec_bytes(&es);
                    self.with_scratch(es_bytes, |this| {
                        for c in cs {
                            es.push(this.neg(c, d)?);
                        }
                        Ok(())
                    })?;
                    return self.conj_checked(es, Some(0));
                }
                let mut moved: Vec<&ClassExpression> = self.alloc_vec(moved_count)?;
                let mut plain: Vec<&ClassExpression> =
                    self.with_scratch(vec_bytes(&moved), |this| this.alloc_vec(plain_count))?;
                for c in cs {
                    self.poll()?;
                    if self.has_dual(c) {
                        moved.push(c);
                    } else {
                        plain.push(c);
                    }
                }
                let mut body = self.with_scratch(
                    sum_bytes(&[vec_bytes(&moved), vec_bytes(&plain)]),
                    |this| {
                        let mut body = this.alloc_vec(plain.len())?;
                        let body_bytes = vec_bytes(&body);
                        this.with_scratch(body_bytes, |this| {
                            for &c in &plain {
                                body.push(this.neg(c, d)?);
                            }
                            Ok(())
                        })?;
                        Ok(body)
                    },
                )?;
                drop(plain);
                let head_cap = moved.len().checked_add(1).ok_or_else(|| {
                    if self.is_bounded() {
                        self.halt = Some(Halt::Memory(usize::MAX));
                    }
                    "memory limit"
                })?;
                let mut head =
                    self.with_scratch(sum_bytes(&[vec_bytes(&moved), vec_bytes(&body)]), |this| {
                        let mut head = this.alloc_vec(head_cap)?;
                        let head_bytes = vec_bytes(&head);
                        this.with_scratch(head_bytes, |this| {
                            for &c in &moved {
                                let h = this.pos_dual(c, d)?;
                                head.push(h);
                            }
                            Ok(())
                        })?;
                        Ok(head)
                    })?;
                drop(moved);
                if head.contains(&TOP) || body.contains(&BOTTOM) {
                    return Ok(BOTTOM);
                }
                body.retain(|&e| e != TOP);
                head.retain(|&e| e != BOTTOM);
                let y =
                    self.fresh_class_checked(sum_bytes(&[vec_bytes(&body), vec_bytes(&head)]))?;
                if head.is_empty() {
                    drop(head);
                    let b = self.conj_checked(body, Some(0))?;
                    self.check_budget(vec_grow_for(&self.out.subs, 1))?;
                    self.out.subs.push((b, y));
                } else {
                    head.push(y);
                    head.sort_unstable();
                    head.dedup();
                    body.sort_unstable();
                    body.dedup();
                    let clause_grow = sum_bytes(&[
                        vec_grow_for(&self.out.clauses, 1),
                        Some(48),
                        vec_bytes(&body),
                        vec_bytes(&head),
                    ]);
                    self.check_budget(clause_grow)?;
                    self.out.push_clause(body, head);
                }
                y
            }
            C::ObjectUnionOf(cs) => {
                let mut es: Vec<Ex> = self.alloc_vec(cs.len())?;
                let es_bytes = vec_bytes(&es);
                self.with_scratch(es_bytes, |this| {
                    for c in cs {
                        es.push(this.neg(c, d)?);
                    }
                    Ok(())
                })?;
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
                        let y = self.fresh_class_checked(vec_bytes(&es))?;
                        self.check_budget(sum_bytes(&[
                            vec_grow_for(&self.out.subs, es.len()),
                            vec_bytes(&es),
                        ]))?;
                        self.out.subs.reserve(es.len());
                        for e in es {
                            self.poll()?;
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
                        let y = self.fresh_class_checked(Some(0))?;
                        let clause_grow = sum_bytes(&[
                            vec_grow_for(&self.out.clauses, 1),
                            Some(48),
                            Some(2 * std::mem::size_of::<Ex>()),
                        ]);
                        self.check_budget(clause_grow)?;
                        self.out.push_clause(Vec::new(), vec![x, y]);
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
                let r = self.role(p)?;
                let m = self.pos_max_card(n - 1, p, f.as_deref(), d)?;
                let y = self.global_or(m)?;
                if y != TOP
                    && y != BOTTOM
                    && let Some(filler) = self.lower_card_filler(f.as_deref())?
                {
                    self.record_card_target(
                        None,
                        CardQuery::AtLeast {
                            role: r,
                            filler,
                            n: u64::from(*n),
                        },
                        vec![y],
                    )?;
                }
                y
            }
            C::ObjectMinCardinality(n, p, f) if self.counting => {
                // ≥n p.f ⊑ y is ⊤ ⊑ y ⊔ ≤(n-1) p.f, written as the paper's at-most clause
                // itself, `p_B(x, z_1) ∧ … ∧ p_B(x, z_n) → y ⊔ ⋁ z_i ≈ z_j`, item 728
                let r = self.role(p)?;
                let b = self.qualifier(f.as_deref(), d)?;
                if b == BOTTOM {
                    return Ok(BOTTOM);
                }
                let y = self.fresh_class_checked(Some(0))?;
                let lazy_grow = sum_bytes(&[
                    vec_grow_for(&self.out.lazy, 1),
                    Some(std::mem::size_of::<Ex>()),
                ]);
                self.check_budget(lazy_grow)?;
                self.out.push_lazy((None, n - 1, r, b, vec![y]));
                if let Some(filler) = self.lower_card_filler(f.as_deref())? {
                    self.record_card_target(
                        None,
                        CardQuery::AtLeast {
                            role: r,
                            filler,
                            n: u64::from(*n),
                        },
                        vec![y],
                    )?;
                }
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
                let e = self.node_checked(Node::Exist(r, nf), Some(0))?;
                let y = self.fresh_class_checked(Some(0))?;
                let clause_grow = sum_bytes(&[
                    vec_grow_for(&self.out.clauses, 1),
                    Some(48),
                    Some(2 * std::mem::size_of::<Ex>()),
                ]);
                self.check_budget(clause_grow)?;
                self.out.push_clause(Vec::new(), vec![e, y]);
                if self.counting
                    && let Some(filler) = self.lower_card_filler(Some(f))?
                {
                    self.record_card_target(
                        None,
                        CardQuery::AtMost {
                            role: r,
                            filler: FillerExpr::not(filler),
                            n: 0,
                        },
                        vec![y],
                    )?;
                }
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
                let r = self.role(p)?;
                let m = self.pos_min_card(n1, p, f.as_deref(), d)?;
                let y = self.global_or(m)?;
                if self.counting
                    && y != TOP
                    && y != BOTTOM
                    && let Some(filler) = self.lower_card_filler(f.as_deref())?
                {
                    self.record_card_target(
                        None,
                        CardQuery::AtMost {
                            role: r,
                            filler,
                            n: u64::from(*n),
                        },
                        vec![y],
                    )?;
                }
                y
            }
            C::ObjectExactCardinality(0, p, f) => {
                let r = self.role(p)?;
                let m = self.pos_min_card(1, p, f.as_deref(), d)?;
                let y = self.global_or(m)?;
                if self.counting
                    && y != TOP
                    && y != BOTTOM
                    && let Some(filler) = self.lower_card_filler(f.as_deref())?
                {
                    self.record_card_target(
                        None,
                        CardQuery::AtMost {
                            role: r,
                            filler,
                            n: 0,
                        },
                        vec![y],
                    )?;
                }
                y
            }
            C::ObjectExactCardinality(n, p, f) if self.counting && self.rooted => {
                // =n p.f ⊑ y is ⊤ ⊑ y ⊔ ≤(n-1) p.f ⊔ ≥(n+1) p.f, with a holder for the
                // maximum: a rooted run keeps its rules (F24, item 728)
                let r = self.role(p)?;
                let lo = self.pos_max_card(n - 1, p, f.as_deref(), d)?;
                let n1 = n.checked_add(1).ok_or("a cardinality too large")?;
                let hi = self.pos_min_card(n1, p, f.as_deref(), d)?;
                if lo == TOP || hi == TOP {
                    return Ok(BOTTOM);
                }
                let mut head: Vec<Ex> = self.alloc_vec(3)?;
                for e in [lo, hi] {
                    if e != BOTTOM {
                        head.push(e);
                    }
                }
                let y = self.fresh_class_checked(vec_bytes(&head))?;
                head.push(y);
                head.sort_unstable();
                head.dedup();
                if head.len() == 1 {
                    return Ok(TOP);
                }
                let clause_grow = sum_bytes(&[
                    vec_grow_for(&self.out.clauses, 1),
                    Some(48),
                    vec_bytes(&head),
                ]);
                self.check_budget(clause_grow)?;
                self.out.push_clause(Vec::new(), head);
                if let Some(filler) = self.lower_card_filler(f.as_deref())? {
                    self.record_card_target(
                        None,
                        CardQuery::Exact {
                            role: r,
                            filler,
                            n: u64::from(*n),
                        },
                        vec![y],
                    )?;
                }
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
                let hi = self.pos_min_card(n1, p, f.as_deref(), d)?;
                if hi == TOP {
                    return Ok(BOTTOM);
                }
                let y = self.fresh_class_checked(Some(0))?;
                if *n == 1 {
                    let e = self.node_checked(Node::Exist(r, b), Some(0))?;
                    if hi == BOTTOM {
                        self.check_budget(vec_grow_for(&self.out.subs, 1))?;
                        self.out.subs.push((e, y));
                    } else {
                        let clause_grow = sum_bytes(&[
                            vec_grow_for(&self.out.clauses, 1),
                            Some(48),
                            Some(3 * std::mem::size_of::<Ex>()),
                        ]);
                        self.check_budget(clause_grow)?;
                        self.out.push_clause(vec![e], vec![y, hi]);
                    }
                } else {
                    let head_len = if hi != BOTTOM { 2 } else { 1 };
                    let mut head = self.alloc_vec(head_len)?;
                    head.push(y);
                    if hi != BOTTOM {
                        head.push(hi);
                    }
                    let lazy_grow = sum_bytes(&[vec_grow_for(&self.out.lazy, 1), vec_bytes(&head)]);
                    self.check_budget(lazy_grow)?;
                    self.out.push_lazy((None, n - 1, r, b, head));
                }
                if let Some(filler) = self.lower_card_filler(f.as_deref())? {
                    self.record_card_target(
                        None,
                        CardQuery::Exact {
                            role: r,
                            filler,
                            n: u64::from(*n),
                        },
                        vec![y],
                    )?;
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
                        let y = self.fresh_class_checked(vec_bytes(&es))?;
                        self.check_budget(sum_bytes(&[
                            vec_grow_for(&self.out.subs, es.len()),
                            vec_bytes(&es),
                        ]))?;
                        self.out.subs.reserve(es.len());
                        for e in es {
                            self.poll()?;
                            self.out.subs.push((e, y));
                        }
                        y
                    }
                }
            }
            C::ObjectHasValue(p, i) if self.rooted => {
                self.poll()?;
                if d > 256 {
                    return Err("class expressions nested too deeply");
                }
                let r = self.role(p)?;
                self.poll()?;
                if d + 1 > 256 {
                    return Err("class expressions nested too deeply");
                }
                let g = self.it.individual(i);
                if g == BOTTOM {
                    BOTTOM
                } else {
                    self.node_checked(Node::Exist(r, g), Some(0))?
                }
            }
            C::ObjectOneOf(_) | C::ObjectHasValue(..) => return Err("individuals"),
            C::ObjectHasSelf(p) if self.diagonals_allowed => self.self_loop(p)?,
            C::ObjectHasSelf(_) => return Err("self restrictions"),
            C::DataSomeValuesFrom(..) | C::DataHasValue(..) if self.data => self.el(c)?,
            C::DataMinCardinality(..) if self.data => self.dt(c, false)?,
            // ∀d.R ⊑ y is ⊤ ⊑ y ⊔ ∃d.¬R, and ≤n d.R ⊑ y is ⊤ ⊑ y ⊔ ≥(n+1) d.R, so the
            // body keeps only atoms of the at-least kind (roadmap item 1388). A rooted
            // run takes the same clauses, whose empty body holds at every term, the
            // constants among them, as the duals of object restrictions do (roadmap
            // item 1599).
            C::DataAllValuesFrom(..) if self.data && self.has_dual(c) => {
                let m = self.pos_dual(c, d)?;
                self.global_or(m)?
            }
            // the checker counts in 64 bits, so n + 1 has an atom for every n the syntax
            // allows
            C::DataMaxCardinality(n, p, r) if self.data => {
                let m = self.dt_at_least(u64::from(*n) + 1, p, r)?;
                self.global_or(m)?
            }
            // =n d.R ⊑ y is ≥n d.R ⊑ y ⊔ ≥(n+1) d.R
            C::DataExactCardinality(n, p, r) if self.data => {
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
                    (_, BOTTOM) => {
                        self.check_budget(vec_grow_for(&self.out.subs, 1))?;
                        self.out.subs.push((lo, y));
                    }
                    (TOP, _) => {
                        let head = sorted2(hi, y);
                        self.check_budget(sum_bytes(&[
                            vec_grow_for(&self.out.clauses, 1),
                            vec_bytes(&head),
                        ]))?;
                        self.out.push_clause(Vec::new(), head);
                    }
                    _ => {
                        let body = vec![lo];
                        let head = sorted2(hi, y);
                        self.check_budget(sum_bytes(&[
                            vec_grow_for(&self.out.clauses, 1),
                            vec_bytes(&body),
                            vec_bytes(&head),
                        ]))?;
                        self.out.push_clause(body, head);
                    }
                }
                y
            }
            _ => return Err("data restrictions"),
        })
    }

    /// Whether a conjunct in a negative position moves to the head as its dual: `F` for
    /// `¬F`, `∃r.¬F` for `∀r.F`, `≥(n+1) r.F` for `≤n r.F` and `≤(n-1) r.F` for `≥n r.F`
    /// when counting, plus `∃d.¬R` for `∀d.R` and `≥(n+1) d.R` for `≤n d.R` in data
    /// attempts, rooted or not (roadmap items 1388 and 1599).
    fn has_dual(&self, c: &ClassExpression) -> bool {
        use ClassExpression as C;
        match c {
            C::ObjectMinCardinality(n, ..) => self.counting && *n >= 2,
            C::ObjectComplementOf(_) | C::ObjectAllValuesFrom(..) => true,
            C::ObjectMaxCardinality(n, ..) => n.checked_add(1).is_some(),
            C::DataAllValuesFrom(ps, _) => self.data && ps.len() == 1,
            C::DataMaxCardinality(..) => self.data,
            _ => false,
        }
    }

    /// Positive normalization of the dual of a negative conjunct for which [`Self::has_dual`]
    /// holds, without cloning `ClassExpression` subtrees.
    fn pos_dual(&mut self, c: &ClassExpression, d: usize) -> Result<Ex, Why> {
        use ClassExpression as C;
        match c {
            C::ObjectMinCardinality(n, p, f) if self.counting && *n >= 2 => {
                self.pos_max_card(n - 1, p, f.as_deref(), d)
            }
            C::ObjectComplementOf(f) => self.pos(f, d),
            C::ObjectAllValuesFrom(p, f) => {
                self.poll()?;
                if d > 256 {
                    return Err("class expressions nested too deeply");
                }
                let r = self.role(p)?;
                let d1 = d + 1;
                self.poll()?;
                if d1 > 256 {
                    return Err("class expressions nested too deeply");
                }
                let nf = self.not(f, d1 + 1)?;
                Ok(if nf == BOTTOM {
                    BOTTOM
                } else {
                    self.it.node(Node::Exist(r, nf))
                })
            }
            C::ObjectMaxCardinality(n, p, f) => {
                let n1 = n.checked_add(1).expect("has_dual checked overflow");
                self.pos_min_card(n1, p, f.as_deref(), d)
            }
            // the data restrictions of a run whose data are the checker's: `∃d.¬R` for
            // `∀d.R` and `≥(n+1) d.R` for `≤n d.R`, which keep every body atom of the
            // at-least kind (roadmap item 1388)
            C::DataAllValuesFrom(ps, r) if self.data && ps.len() == 1 => {
                if !self.it.dt_checker(&ps[0]) {
                    return Err("a data restriction outside the datatype checker");
                }
                let x = self.it.dt_range(r)?;
                let not = self
                    .it
                    .dt_run
                    .as_deref_mut()
                    .expect("a checker existential in a run with checker components")
                    .not(&mut self.it.dt, x)?;
                Ok(self.it.dt_node(&ps[0], true, 1, not))
            }
            C::DataMaxCardinality(n, p, r) if self.data => {
                self.dt_at_least(u64::from(*n) + 1, p, r)
            }
            _ => unreachable!("pos_dual called on expression without a dual"),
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
                self.out.push_clause(Vec::new(), vec![m, y]);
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

    /// The role schema of a flattened inclusion `⊤ ⊑ ∀p.¬A ⊔ H` (F24, guarded concept
    /// inclusions): no conjunct on the left, one disjunct `∀p.¬A` with a class name A,
    /// and every other disjunct a class name. The answer is that disjunct's position with
    /// p and A, and the inclusion is then normalized as `∃p.A ⊑ H`, exactly as the axiom
    /// written that way is. The two are equivalent, since an element lacks `∀p.¬A` just
    /// when it has a p-successor in A, and the rewrite names no fresh class. The plain
    /// form is a clause of every context with the universal in its head. The rewritten
    /// form fires only where the restriction holds.
    ///
    /// A run that counts keeps the plain form, since its cardinality index records the
    /// universal, and so does a schema with a second universal, a filler or a disjunct
    /// that is no class name, or the filler `owl:Nothing`, which makes a tautology.
    ///
    /// A rooted run keeps the plain form too. The two forms are equivalent, but the
    /// rooted rules search them differently: the existential restriction in the body is
    /// a premise over a successor, which nominals, inverse roles and self restrictions
    /// let the root derive in many more ways than the universal in the head, and an
    /// ontology of six such axioms then passes the rooted bound on derived conclusions
    /// that the plain form stays far within. The rewriting is an optimization, so it
    /// applies only where it cannot cost a complete answer under the same bound.
    fn role_guard<'e>(
        &self,
        left_empty: bool,
        right: &[SubRhs<'e>],
    ) -> Option<(usize, &'e ObjectPropertyExpression, &'e ClassExpression)> {
        use ClassExpression as C;
        if !self.role_schema
            || self.rooted
            || self.counting
            || self.card_atoms.is_some()
            || !left_empty
        {
            return None;
        }
        let mut found = None;
        for (i, item) in right.iter().enumerate() {
            match *item {
                SubRhs::Expr(C::Class(k))
                    if !matches!(k.as_str(), vocab::OWL_THING | vocab::OWL_NOTHING) => {}
                SubRhs::Expr(C::ObjectAllValuesFrom(p, f)) if found.is_none() => {
                    let C::ObjectComplementOf(a) = f.as_ref() else {
                        return None;
                    };
                    match a.as_ref() {
                        C::Class(k) if k.as_str() != vocab::OWL_NOTHING => {
                            found = Some((i, p, a.as_ref()));
                        }
                        _ => return None,
                    }
                }
                _ => return None,
            }
        }
        found
    }

    /// `⊓lhs ⊑ ⊔rhs`.
    fn sub(&mut self, lhs: &[&ClassExpression], rhs: &[&ClassExpression]) -> Result<(), Why> {
        if self.order {
            let _ = self
                .sub_order(lhs, rhs, 0, false)
                .expect("non-neg sub_order always returns Some")?;
            return Ok(());
        }
        use ClassExpression as C;
        let mut left: Vec<&ClassExpression> = Vec::new();
        let mut right: Vec<SubRhs<'_>> = Vec::new();
        let mut todo_l: Vec<&ClassExpression> = self.alloc_vec(lhs.len())?;
        todo_l.extend(lhs.iter().copied());
        let mut todo_r: Vec<SubRhs<'_>> =
            self.with_scratch(vec_bytes(&todo_l), |this| this.alloc_vec(rhs.len()))?;
        todo_r.extend(rhs.iter().copied().map(SubRhs::Expr));
        let mut steps = 0usize;
        while !todo_l.is_empty() || !todo_r.is_empty() {
            self.poll()?;
            steps += 1;
            if steps > 4096 {
                return Err("class expressions nested too deeply");
            }
            let live = sum_bytes(&[
                vec_bytes(&left),
                vec_bytes(&right),
                vec_bytes(&todo_l),
                vec_bytes(&todo_r),
            ]);
            if let Some(c) = todo_l.pop() {
                match c {
                    C::ObjectIntersectionOf(cs) => {
                        self.admit_vec_grow(&todo_l, cs.len(), live)?;
                        todo_l.extend(cs.iter());
                    }
                    // a complement, a universal or a maximum on the left is its dual on the
                    // right, which keeps the clause's body
                    C::ObjectComplementOf(f) => {
                        self.admit_vec_grow(&todo_r, 1, live)?;
                        todo_r.push(SubRhs::Expr(f.as_ref()));
                    }
                    c if self.has_dual(c) => {
                        self.admit_vec_grow(&todo_r, 1, live)?;
                        todo_r.push(SubRhs::Dual(c));
                    }
                    C::Class(k) if k.as_str() == vocab::OWL_THING => {}
                    c => {
                        self.admit_vec_grow(&left, 1, live)?;
                        left.push(c);
                    }
                }
                continue;
            }
            if let Some(item) = todo_r.pop() {
                match item {
                    SubRhs::Expr(C::ObjectUnionOf(cs)) => {
                        self.admit_vec_grow(&todo_r, cs.len(), live)?;
                        todo_r.extend(cs.iter().map(SubRhs::Expr));
                    }
                    SubRhs::Expr(C::ObjectComplementOf(f)) => {
                        self.admit_vec_grow(&todo_l, 1, live)?;
                        todo_l.push(f.as_ref());
                    }
                    SubRhs::Expr(C::Class(k)) if k.as_str() == vocab::OWL_NOTHING => {}
                    item => {
                        self.admit_vec_grow(&right, 1, live)?;
                        right.push(item);
                    }
                }
            }
        }
        drop(todo_l);
        drop(todo_r);
        // the role schema's universal moves to the body as its existential restriction
        let schema = self.role_guard(left.is_empty(), &right);
        if let Some((at, _, _)) = schema {
            right.remove(at);
        }
        let mut body =
            self.with_scratch(sum_bytes(&[vec_bytes(&left), vec_bytes(&right)]), |this| {
                let mut body = this.alloc_vec(left.len() + usize::from(schema.is_some()))?;
                let body_bytes = vec_bytes(&body);
                this.with_scratch(body_bytes, |this| {
                    for &c in &left {
                        body.push(this.neg(c, 0)?);
                    }
                    if let Some((_, p, a)) = schema {
                        // as `neg` normalizes `∃p.A` on the left of an inclusion
                        body.push(this.neg_some(p, Some(a), 1)?);
                    }
                    Ok(())
                })?;
                Ok(body)
            })?;
        drop(left);
        let mut dual_targets: Vec<(CardQuery, Ex)> = Vec::new();
        let mut head =
            self.with_scratch(sum_bytes(&[vec_bytes(&body), vec_bytes(&right)]), |this| {
                let mut head = this.alloc_vec(right.len())?;
                let head_bytes = vec_bytes(&head);
                this.with_scratch(head_bytes, |this| {
                    for &item in &right {
                        let h = this.pos_rhs(item, 0)?;
                        head.push(h);
                        if let Some(q) = this.rhs_dual_query(item)? {
                            this.check_budget(sum_bytes(&[
                                vec_grow_for(&dual_targets, 1),
                                Some(q.filler().bytes()),
                            ]))?;
                            dual_targets.push((q, h));
                        }
                    }
                    Ok(())
                })?;
                Ok(head)
            })?;
        drop(right);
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
        if !dual_targets.is_empty() && body.len() <= 1 && head.len() >= 2 {
            let guard = body.first().copied();
            for (q, h_dual) in dual_targets {
                let rest: Vec<Ex> = head.iter().copied().filter(|&x| x != h_dual).collect();
                if !rest.is_empty() {
                    self.record_card_target(guard, q, rest)?;
                }
            }
        }
        if head.len() <= 1 {
            let x = head.first().copied().unwrap_or(BOTTOM);
            drop(head);
            let y = self.conj_checked(body, Some(0))?;
            if x != y {
                self.check_budget(vec_grow_for(&self.out.subs, 1))?;
                self.out.subs.push((y, x));
            }
        } else {
            let clause_grow = sum_bytes(&[
                vec_grow_for(&self.out.clauses, 1),
                Some(48),
                vec_bytes(&body),
                vec_bytes(&head),
            ]);
            self.check_budget(clause_grow)?;
            self.out.push_clause(body, head);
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
        let mut refs: Vec<&ClassExpression> = match self.alloc_vec(cs.len()) {
            Ok(v) => v,
            Err(why) => return Some(Err(why)),
        };
        refs.extend(cs.iter());
        let refs_bytes = vec_bytes(&refs);
        let prev = self.scratch_bytes;
        let Some(next) = refs_bytes.and_then(|b| prev.checked_add(b)) else {
            if self.is_bounded() {
                self.halt = Some(Halt::Memory(usize::MAX));
                return Some(Err("memory limit"));
            }
            return self.sub_order(&refs, &[], depth, true);
        };
        self.scratch_bytes = next;
        let res = self.sub_order(&refs, &[], depth, true);
        self.scratch_bytes = prev;
        res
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
        lhs: &[&ClassExpression],
        rhs: &[&ClassExpression],
        depth: usize,
        as_neg: bool,
    ) -> Option<Result<Ex, Why>> {
        use ClassExpression as C;
        if depth > 256 {
            return Some(Err("class expressions nested too deeply"));
        }
        let mut left: Vec<(&ClassExpression, usize)> = Vec::new();
        let mut mins_l: Vec<(
            u32,
            &ObjectPropertyExpression,
            Option<&ClassExpression>,
            usize,
        )> = Vec::new();
        let mut exacts_l: Vec<(
            u32,
            &ObjectPropertyExpression,
            Option<&ClassExpression>,
            usize,
        )> = Vec::new();
        let mut right: Vec<(SubRhs<'_>, usize)> = Vec::new();
        let mut todo_l: Vec<(&ClassExpression, usize)> = match self.alloc_vec(lhs.len()) {
            Ok(v) => v,
            Err(why) => return Some(Err(why)),
        };
        todo_l.extend(lhs.iter().map(|&c| (c, depth)));
        let mut todo_r: Vec<(SubRhs<'_>, usize)> =
            match self.with_scratch(vec_bytes(&todo_l), |this| this.alloc_vec(rhs.len())) {
                Ok(v) => v,
                Err(why) => return Some(Err(why)),
            };
        todo_r.extend(rhs.iter().map(|&c| (SubRhs::Expr(c), depth)));
        let mut steps = 0usize;
        while !todo_l.is_empty() || !todo_r.is_empty() {
            if let Err(why) = self.poll() {
                return Some(Err(why));
            }
            steps += 1;
            if steps > 4096 {
                return if as_neg {
                    None
                } else {
                    Some(Err("class expressions nested too deeply"))
                };
            }
            let live = sum_bytes(&[
                vec_bytes(&left),
                vec_bytes(&mins_l),
                vec_bytes(&exacts_l),
                vec_bytes(&right),
                vec_bytes(&todo_l),
                vec_bytes(&todo_r),
            ]);
            if let Some((c, cd)) = todo_l.pop() {
                if cd > 256 {
                    return Some(Err("class expressions nested too deeply"));
                }
                let nd = cd + 1;
                match c {
                    C::ObjectIntersectionOf(cs) => {
                        if let Err(why) = self.admit_vec_grow(&todo_l, cs.len(), live) {
                            return Some(Err(why));
                        }
                        todo_l.extend(cs.iter().map(|x| (x, nd)));
                    }
                    C::ObjectExactCardinality(0, p, f) => {
                        if let Err(why) = self.admit_vec_grow(&todo_r, 1, live) {
                            return Some(Err(why));
                        }
                        todo_r.push((SubRhs::MinCard(1, p, f.as_deref()), nd));
                    }
                    C::ObjectExactCardinality(n, p, f) => {
                        if let Err(why) = self.admit_vec_grow(&exacts_l, 1, live) {
                            return Some(Err(why));
                        }
                        exacts_l.push((*n, p, f.as_deref(), nd));
                    }
                    C::ObjectMinCardinality(0, ..) => {}
                    C::ObjectMinCardinality(n, p, f) if *n >= 2 => {
                        if let Err(why) = self.admit_vec_grow(&mins_l, 1, live) {
                            return Some(Err(why));
                        }
                        mins_l.push((*n, p, f.as_deref(), nd));
                    }
                    C::ObjectMaxCardinality(n, p, f) => {
                        let Some(n1) = n.checked_add(1) else {
                            return Some(Err("a cardinality too large"));
                        };
                        if let Err(why) = self.admit_vec_grow(&todo_r, 1, live) {
                            return Some(Err(why));
                        }
                        todo_r.push((SubRhs::MinCard(n1, p, f.as_deref()), cd));
                    }
                    C::ObjectComplementOf(f) => {
                        if let Err(why) = self.admit_vec_grow(&todo_r, 1, live) {
                            return Some(Err(why));
                        }
                        todo_r.push((SubRhs::Expr(f.as_ref()), nd));
                    }
                    c if self.has_dual(c) => {
                        if let Err(why) = self.admit_vec_grow(&todo_r, 1, live) {
                            return Some(Err(why));
                        }
                        todo_r.push((SubRhs::Dual(c), cd));
                    }
                    C::Class(k) if k.as_str() == vocab::OWL_THING => {}
                    c => {
                        if let Err(why) = self.admit_vec_grow(&left, 1, live) {
                            return Some(Err(why));
                        }
                        left.push((c, cd));
                    }
                }
                continue;
            }
            if let Some((item, cd)) = todo_r.pop() {
                if cd > 256 {
                    return Some(Err("class expressions nested too deeply"));
                }
                let nd = cd + 1;
                match item {
                    SubRhs::Expr(C::ObjectUnionOf(cs)) => {
                        if let Err(why) = self.admit_vec_grow(&todo_r, cs.len(), live) {
                            return Some(Err(why));
                        }
                        todo_r.extend(cs.iter().map(|x| (SubRhs::Expr(x), nd)));
                    }
                    SubRhs::Expr(C::ObjectComplementOf(f)) => {
                        if let Err(why) = self.admit_vec_grow(&todo_l, 1, live) {
                            return Some(Err(why));
                        }
                        todo_l.push((f.as_ref(), nd));
                    }
                    SubRhs::Expr(C::Class(k)) if k.as_str() == vocab::OWL_NOTHING => {}
                    item => {
                        if let Err(why) = self.admit_vec_grow(&right, 1, live) {
                            return Some(Err(why));
                        }
                        right.push((item, cd));
                    }
                }
            }
        }
        drop(todo_l);
        drop(todo_r);
        Some(self.finish_sub_order(left, mins_l, exacts_l, right, as_neg))
    }

    #[allow(clippy::type_complexity)]
    fn finish_sub_order<'e>(
        &mut self,
        left: Vec<(&'e ClassExpression, usize)>,
        mins_l: Vec<(
            u32,
            &'e ObjectPropertyExpression,
            Option<&'e ClassExpression>,
            usize,
        )>,
        exacts_l: Vec<(
            u32,
            &'e ObjectPropertyExpression,
            Option<&'e ClassExpression>,
            usize,
        )>,
        right: Vec<(SubRhs<'e>, usize)>,
        as_neg: bool,
    ) -> Result<Ex, Why> {
        // Normalize every subexpression before tautology short-circuits so unsupported
        // roles, fillers, cardinalities, or depth limits reject the axiom consistently.
        let body_cap = left.len().checked_add(exacts_l.len()).ok_or_else(|| {
            if self.is_bounded() {
                self.halt = Some(Halt::Memory(usize::MAX));
            }
            "memory limit"
        })?;
        let mut body = self.with_scratch(
            sum_bytes(&[
                vec_bytes(&left),
                vec_bytes(&mins_l),
                vec_bytes(&exacts_l),
                vec_bytes(&right),
            ]),
            |this| {
                let mut body = this.alloc_vec(body_cap)?;
                let body_bytes = vec_bytes(&body);
                this.with_scratch(body_bytes, |this| {
                    for &(c, cd) in &left {
                        body.push(this.neg(c, cd)?);
                    }
                    Ok(())
                })?;
                Ok(body)
            },
        )?;
        drop(left);
        let mins_cap = mins_l.len().checked_add(exacts_l.len()).ok_or_else(|| {
            if self.is_bounded() {
                self.halt = Some(Halt::Memory(usize::MAX));
            }
            "memory limit"
        })?;
        let mut min_queries: Vec<((u32, Role, Ex), CardQuery, Option<Ex>)> = Vec::new();
        let mut norm_mins: Vec<(u32, Role, Ex)> = self.with_scratch(
            sum_bytes(&[
                vec_bytes(&mins_l),
                vec_bytes(&exacts_l),
                vec_bytes(&right),
                vec_bytes(&body),
            ]),
            |this| {
                let mut norm_mins = this.alloc_vec(mins_cap)?;
                let mins_bytes = vec_bytes(&norm_mins);
                this.with_scratch(mins_bytes, |this| {
                    for &(n, p, f, cd) in &mins_l {
                        let r = this.role(p)?;
                        let b = this.qualifier(f, cd)?;
                        norm_mins.push((n, r, b));
                        if let Some(filler) = this.lower_card_filler(f)? {
                            this.check_budget(sum_bytes(&[
                                vec_grow_for(&min_queries, 1),
                                Some(filler.bytes()),
                            ]))?;
                            min_queries.push((
                                (n, r, b),
                                CardQuery::AtLeast {
                                    role: r,
                                    filler,
                                    n: u64::from(n),
                                },
                                None,
                            ));
                        }
                    }
                    Ok(())
                })?;
                Ok(norm_mins)
            },
        )?;
        drop(mins_l);
        let head_cap = right.len().checked_add(exacts_l.len()).ok_or_else(|| {
            if self.is_bounded() {
                self.halt = Some(Halt::Memory(usize::MAX));
            }
            "memory limit"
        })?;
        let mut dual_targets: Vec<(CardQuery, Ex)> = Vec::new();
        let mut head = self.with_scratch(
            sum_bytes(&[
                vec_bytes(&exacts_l),
                vec_bytes(&right),
                vec_bytes(&body),
                vec_bytes(&norm_mins),
            ]),
            |this| {
                let mut head = this.alloc_vec(head_cap)?;
                let head_bytes = vec_bytes(&head);
                this.with_scratch(head_bytes, |this| {
                    for &(item, cd) in &right {
                        let h = this.pos_rhs(item, cd)?;
                        head.push(h);
                        if let Some(q) = this.rhs_dual_query(item)? {
                            this.check_budget(sum_bytes(&[
                                vec_grow_for(&dual_targets, 1),
                                Some(q.filler().bytes()),
                            ]))?;
                            dual_targets.push((q, h));
                        }
                    }
                    Ok(())
                })?;
                Ok(head)
            },
        )?;
        drop(right);
        let exacts_scratch = sum_bytes(&[
            vec_bytes(&exacts_l),
            vec_bytes(&body),
            vec_bytes(&norm_mins),
            vec_bytes(&head),
        ]);
        self.with_scratch(exacts_scratch, |this| {
            for &(n, p, f, cd) in &exacts_l {
                let r = this.role(p)?;
                let b = match f {
                    Some(f) if n == 1 => this.neg(f, cd)?,
                    _ => this.qualifier(f, cd)?,
                };
                if b == BOTTOM {
                    body.push(BOTTOM);
                    continue;
                }
                let n1 = n.checked_add(1).ok_or("a cardinality too large")?;
                let h = this.pos_min_card(n1, p, f, cd)?;
                head.push(h);
                if n == 1 {
                    body.push(this.node_checked(Node::Exist(r, b), Some(0))?);
                } else {
                    norm_mins.push((n, r, b));
                    if let Some(filler) = this.lower_card_filler(f)? {
                        this.check_budget(sum_bytes(&[
                            vec_grow_for(&min_queries, 1),
                            Some(filler.bytes()),
                        ]))?;
                        min_queries.push((
                            (n, r, b),
                            CardQuery::Exact {
                                role: r,
                                filler,
                                n: u64::from(n),
                            },
                            Some(h),
                        ));
                    }
                }
            }
            Ok(())
        })?;
        drop(exacts_l);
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
                drop(norm_mins);
                drop(head);
                return self.conj_checked(body, Some(0));
            }
            let live = sum_bytes(&[vec_bytes(&body), vec_bytes(&norm_mins), vec_bytes(&head)]);
            let y = self.fresh_class_checked(live)?;
            self.admit_vec_grow(&head, 1, live)?;
            head.push(y);
            head.sort_unstable();
            head.dedup();
            y
        } else {
            TOP
        };
        if norm_mins.is_empty() {
            drop(norm_mins);
            if !dual_targets.is_empty() && body.len() <= 1 && head.len() >= 2 {
                let guard = body.first().copied();
                for (q, h_dual) in dual_targets {
                    let rest: Vec<Ex> = head.iter().copied().filter(|&x| x != h_dual).collect();
                    if !rest.is_empty() {
                        self.record_card_target(guard, q, rest)?;
                    }
                }
            }
            if head.len() <= 1 {
                let x = head.first().copied().unwrap_or(BOTTOM);
                drop(head);
                let y = self.conj_checked(body, Some(0))?;
                if x != y {
                    self.check_budget(vec_grow_for(&self.out.subs, 1))?;
                    self.out.subs.push((y, x));
                }
            } else {
                let clause_grow = sum_bytes(&[
                    vec_grow_for(&self.out.clauses, 1),
                    Some(48),
                    vec_bytes(&body),
                    vec_bytes(&head),
                ]);
                self.check_budget(clause_grow)?;
                self.out.push_clause(body, head);
            }
            return Ok(ret);
        }
        // Validate all operands first. An exact bound has already contributed
        // its upper alternative to the head, which must survive even if its
        // minimum is implied. Only identical roles and qualifiers can merge.
        if norm_mins.len() > 1 {
            super::dl_rules::sort_polled_by(
                &mut norm_mins,
                |a, b| (a.1, a.2, std::cmp::Reverse(a.0)) < (b.1, b.2, std::cmp::Reverse(b.0)),
                &mut |_| self.poll(),
            )?;
            let mut kept = 1;
            for read in 1..norm_mins.len() {
                self.poll()?;
                let (_, r, b) = norm_mins[read];
                let (_, prev_r, prev_b) = norm_mins[kept - 1];
                if (r, b) != (prev_r, prev_b) {
                    norm_mins[kept] = norm_mins[read];
                    kept += 1;
                }
            }
            norm_mins.truncate(kept);
            // Preserve the previous choice of primary guard and witness order.
            super::dl_rules::sort_polled_by(
                &mut norm_mins,
                |a, b| (std::cmp::Reverse(a.0), a.1, a.2) < (std::cmp::Reverse(b.0), b.1, b.2),
                &mut |_| self.poll(),
            )?;
        }
        let base_guard = if body.is_empty() {
            None
        } else {
            let live = sum_bytes(&[vec_bytes(&body), vec_bytes(&norm_mins), vec_bytes(&head)]);
            let clone_bytes = body.len().checked_mul(std::mem::size_of::<Ex>());
            self.check_budget(sum_bytes(&[live, clone_bytes]))?;
            Some(self.conj_checked(body.clone(), live)?)
        };
        for &(n_i, r_i, b_i) in &norm_mins[1..] {
            let live = sum_bytes(&[vec_bytes(&body), vec_bytes(&norm_mins), vec_bytes(&head)]);
            let y_i = self.fresh_class_checked(live)?;
            let step_grow = sum_bytes(&[
                live,
                vec_grow_for(&self.out.lazy, 1),
                Some(std::mem::size_of::<Ex>()),
                vec_grow_for(&body, 1),
            ]);
            self.check_budget(step_grow)?;
            self.out
                .push_lazy((base_guard, n_i - 1, r_i, b_i, vec![y_i]));
            if let Some((_, q, _)) = min_queries.iter().find(|(k, _, _)| *k == (n_i, r_i, b_i)) {
                let q_at_least = CardQuery::AtLeast {
                    role: q.role(),
                    filler: q.filler().clone(),
                    n: u64::from(n_i),
                };
                self.record_card_target(base_guard, q_at_least, vec![y_i])?;
            }
            body.push(y_i);
        }
        let (n_0, r_0, b_0) = norm_mins[0];
        drop(norm_mins);
        let primary_guard = if body.is_empty() {
            drop(body);
            None
        } else {
            Some(self.conj_checked(body, vec_bytes(&head))?)
        };
        if let Some((_, q, drop_hi)) = min_queries.iter().find(|(k, _, _)| *k == (n_0, r_0, b_0)) {
            let target_head: Vec<Ex> = match drop_hi {
                Some(hi) => {
                    let rest: Vec<Ex> = head.iter().copied().filter(|&x| x != *hi).collect();
                    if rest.is_empty() { vec![BOTTOM] } else { rest }
                }
                None => {
                    if head.is_empty() {
                        vec![BOTTOM]
                    } else {
                        head.clone()
                    }
                }
            };
            self.record_card_target(primary_guard, q.clone(), target_head)?;
        }
        let lazy_grow = sum_bytes(&[vec_grow_for(&self.out.lazy, 1), vec_bytes(&head)]);
        self.check_budget(lazy_grow)?;
        self.out.push_lazy((primary_guard, n_0 - 1, r_0, b_0, head));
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
                let mut rs = self.alloc_vec(ps.len())?;
                for p in ps {
                    self.poll()?;
                    rs.push(self.role(p)?);
                }
                match rs.len() {
                    0 => {}
                    1 => self.out.role_subs.push((rs[0], s)),
                    _ => {
                        let chain_grow = sum_bytes(&[
                            vec_grow_for(&self.out.chains, 1),
                            Some(32),
                            vec_bytes(&rs),
                        ]);
                        self.check_budget(chain_grow)?;
                        self.out.push_chain(rs, s);
                    }
                }
            }
            K::EquivalentObjectProperties(ps) => {
                let mut rs = self.alloc_vec(ps.len())?;
                for p in ps {
                    self.poll()?;
                    rs.push(self.role(p)?);
                }
                self.check_budget(sum_bytes(&[
                    vec_grow_for(&self.out.role_subs, rs.len()),
                    vec_bytes(&rs),
                ]))?;
                self.out.role_subs.reserve(rs.len());
                for w in 0..rs.len() {
                    self.poll()?;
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
                self.out.push_chain(vec![r, r], r);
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
                self.record_card_premise(m, r, None, CardKind::Max, 1)?;
            }
            K::DisjointObjectProperties(ps) => {
                let existing_bytes = self.out.bytes_fast();
                let out_len = self.out.rdis.len();
                let out_cap = self.out.rdis.capacity();
                let inverse = &mut self.out.inverse;
                if let Some(group) = super::horn::emit_role_disjoint_group(
                    ps.as_slice(),
                    self.it,
                    |it, p| role_in(it, inverse, p),
                    existing_bytes,
                    out_len,
                    out_cap,
                    self.budget.as_deref_mut(),
                    self.stop,
                    &mut self.halt,
                )? {
                    self.out.push_rdis(group);
                }
            }
            K::AsymmetricObjectProperty(p) => {
                let (r, i) = (self.role(p)?, self.role(&p.inverse())?);
                let g = role_disjoint_pair(r, i);
                if let Some(b) = self.budget.as_deref_mut() {
                    let g_bytes = g
                        .capacity()
                        .saturating_mul(std::mem::size_of::<(Role, bool)>());
                    let outer_grow = vec_grow_for(&self.out.rdis, 1).unwrap_or(usize::MAX);
                    let extra = self
                        .out
                        .bytes_fast()
                        .saturating_add(g_bytes)
                        .saturating_add(outer_grow);
                    if let Err(h) = b.check(self.it, extra) {
                        self.halt = Some(h);
                        return Err("memory budget exceeded");
                    }
                }
                self.out.push_rdis(g);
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

    fn disjoint_unique(&mut self, unique: &[&ClassExpression]) -> Result<(), Why> {
        if unique.len() < 2 {
            return Ok(());
        }
        let mut es = self.alloc_vec(unique.len())?;
        let es_bytes = vec_bytes(&es);
        self.with_scratch(es_bytes, |this| {
            for &c in unique {
                es.push(this.neg(c, 0)?);
            }
            Ok(())
        })?;
        es.sort_unstable();
        let mut last_empty = None;
        for w in es.windows(2) {
            if w[0] == w[1] && w[0] != BOTTOM && last_empty != Some(w[0]) {
                self.check_budget(sum_bytes(&[
                    vec_grow_for(&self.out.subs, 1),
                    vec_bytes(&es),
                ]))?;
                self.out.subs.push((w[0], BOTTOM));
                last_empty = Some(w[0]);
            }
        }
        es.dedup();
        es.retain(|&e| e != BOTTOM);
        if es.len() >= 2 {
            let disj_grow = sum_bytes(&[
                vec_grow_for(&self.out.disjoint, 1),
                Some(24),
                vec_bytes(&es),
            ]);
            self.check_budget(disj_grow)?;
            self.out.push_disjoint(es);
        }
        Ok(())
    }

    fn axiom(&mut self, ax: &AxiomKind, comparison_steps: &mut usize) -> Result<(), Why> {
        use super::dl_reduce::{btree_set_bytes, ce_retained_bytes, ind_retained_bytes};
        use AxiomKind as K;
        use ClassExpression as C;
        match ax {
            K::SubClassOf(c, d) => self.sub(&[c], &[d]),
            K::EquivalentClasses(cs) => {
                if self.split_named_one_of
                    && let Some(split) = super::index::split_named_one_of_polled(ax, &mut || {
                        if (self.stop)() {
                            self.halt = Some(Halt::Stopped);
                            Err("cancelled")
                        } else {
                            Ok(())
                        }
                    })?
                {
                    return self.sub(&[split.class_ce], &[split.members_ce]);
                }
                let mut refs: Vec<&ClassExpression> = self.alloc_vec(cs.len())?;
                refs.extend(cs.iter());
                let cs_bytes = vec_bytes(&refs);
                self.with_scratch(cs_bytes, |this| {
                    for w in 0..refs.len() {
                        let next = refs[(w + 1) % refs.len()];
                        if refs[w] != next {
                            this.sub(&[refs[w]], &[next])?;
                        }
                    }
                    Ok(())
                })
            }
            K::DisjointClasses(cs) => {
                let (unique, repeated) = self.split_multiset_checked(cs)?;
                let rep_scratch = sum_bytes(&[vec_bytes(&unique), vec_bytes(&repeated)]);
                self.with_scratch(rep_scratch, |this| {
                    for &r in &repeated {
                        this.empty(r)?;
                    }
                    Ok(())
                })?;
                drop(repeated);
                self.with_scratch(vec_bytes(&unique), |this| this.disjoint_unique(&unique))
            }
            K::DisjointUnion(c, ds) => {
                let (unique, repeated) = self.split_multiset_checked(ds)?;
                let c_heap = c.as_str().len();
                let union_base = sum_bytes(&[vec_bytes(&unique), vec_bytes(&repeated)]);
                self.check_budget(sum_bytes(&[union_base, Some(c_heap)]))?;
                let c_expr = C::Class(c.clone());
                let union_scratch = sum_bytes(&[union_base, Some(ce_retained_bytes(&c_expr))]);
                self.with_scratch(union_scratch, |this| {
                    this.sub(&[&c_expr], &unique)?;
                    for &d in &unique {
                        this.sub(&[d], &[&c_expr])?;
                    }
                    for &r in &repeated {
                        this.empty(r)?;
                    }
                    Ok(())
                })?;
                drop(c_expr);
                drop(repeated);
                self.with_scratch(vec_bytes(&unique), |this| this.disjoint_unique(&unique))
            }
            K::ObjectPropertyDomain(p, c) => {
                let dom_need = p
                    .named()
                    .as_str()
                    .len()
                    .checked_add(std::mem::size_of::<ClassExpression>())
                    .and_then(|b| b.checked_add(vocab::OWL_THING.len()));
                self.check_budget(dom_need)?;
                let dom = C::ObjectSomeValuesFrom(p.clone(), Box::new(C::Class(Class::thing())));
                self.with_scratch(Some(ce_retained_bytes(&dom)), |this| {
                    this.sub(&[&dom], &[c])
                })
            }
            K::ObjectPropertyRange(p, orig_c) => {
                let r = self.role(p)?;
                let c = self.pos(orig_c, 0)?;
                if c != TOP {
                    self.check_budget(vec_grow_for(&self.out.ranges, 1))?;
                    self.out.ranges.push((r, c));
                    if let Some(filler) = self.lower_card_filler(Some(orig_c))? {
                        self.record_card_range(r, filler)?;
                    }
                }
                Ok(())
            }
            // the assertions outside OWL 2 EL, read as singleton inclusions
            K::ClassAssertion(c, i) if self.rooted => {
                let one_need = btree_set_bytes::<Individual>(1).checked_add(ind_retained_bytes(i));
                self.check_budget(one_need)?;
                let one = C::ObjectOneOf([i.clone()].into());
                self.with_scratch(Some(ce_retained_bytes(&one)), |this| {
                    this.sub(&[&one], &[c])
                })
            }
            K::ObjectPropertyAssertion(p, a, b) if self.rooted => {
                let need = sum_bytes(&[
                    Some(btree_set_bytes::<Individual>(1)),
                    Some(ind_retained_bytes(a)),
                    Some(p.named().as_str().len()),
                    Some(ind_retained_bytes(b)),
                ]);
                self.check_budget(need)?;
                let lhs = C::ObjectOneOf([a.clone()].into());
                let rhs = C::ObjectHasValue(p.clone(), b.clone());
                let scratch = ce_retained_bytes(&lhs).checked_add(ce_retained_bytes(&rhs));
                self.with_scratch(scratch, |this| this.sub(&[&lhs], &[&rhs]))
            }
            K::NegativeObjectPropertyAssertion(p, a, b) if self.rooted => {
                let need = sum_bytes(&[
                    Some(btree_set_bytes::<Individual>(1)),
                    Some(ind_retained_bytes(a)),
                    Some(p.named().as_str().len()),
                    Some(ind_retained_bytes(b)),
                    Some(vocab::OWL_NOTHING.len()),
                ]);
                self.check_budget(need)?;
                let l1 = C::ObjectOneOf([a.clone()].into());
                let l2 = C::ObjectHasValue(p.clone(), b.clone());
                let rhs = C::Class(Class::nothing());
                let scratch = sum_bytes(&[
                    Some(ce_retained_bytes(&l1)),
                    Some(ce_retained_bytes(&l2)),
                    Some(ce_retained_bytes(&rhs)),
                ]);
                self.with_scratch(scratch, |this| this.sub(&[&l1, &l2], &[&rhs]))
            }
            // the data axioms of a run whose data properties are all the checker's, as the
            // Horn normalization takes them (roadmap item 768)
            K::DataPropertyAssertion(d, a, v) | K::NegativeDataPropertyAssertion(d, a, v)
                if self.rooted && self.data && self.it.dt_checker(d) =>
            {
                let positive = matches!(ax, K::DataPropertyAssertion(..));
                let value = self.it.dt_literal(v)?;
                let atom = self.it.dt_node(d, positive, u64::from(positive), value);
                let nominal = self.it.individual(a);
                self.check_budget(vec_grow_for(&self.out.subs, 1))?;
                self.out.subs.push((nominal, atom));
                Ok(())
            }
            K::DataPropertyDomain(d, c) if self.data => {
                let need = sum_bytes(&[
                    Some(std::mem::size_of::<DataProperty>()),
                    Some(d.as_str().len()),
                    Some(vocab::RDFS_LITERAL.len()),
                ]);
                self.check_budget(need)?;
                let dom = C::DataSomeValuesFrom(
                    vec![d.clone()],
                    DataRange::Datatype(Datatype::new(vocab::RDFS_LITERAL)),
                );
                self.with_scratch(Some(ce_retained_bytes(&dom)), |this| {
                    this.sub(&[&dom], &[c])
                })
            }
            K::DataPropertyRange(d, r) if self.data && self.it.dt_checker(d) => {
                let x = self.it.dt_range(r)?;
                let r = self.it.role(RoleName::Data(d.clone()));
                self.check_budget(vec_grow_for(&self.out.dt_ranges, 1))?;
                self.out.dt_ranges.push((r, x));
                Ok(())
            }
            K::FunctionalDataProperty(d) if self.data && self.it.dt_checker(d) => {
                let r = self.it.role(RoleName::Data(d.clone()));
                self.check_budget(vec_grow_for(&self.out.functional, 1))?;
                self.out.functional.push(r);
                Ok(())
            }
            // the pairs of a disjointness of checker properties, which the components put
            // in one component and the checker reads as disjoint pairs, as the Horn rules
            // take them; one with a property outside the checker, such as the top or
            // bottom data property, is left out (roadmap item 1388); a rooted run takes the
            // same pairs, which hold of the values at every term (roadmap item 1599)
            K::DisjointDataProperties(ps) if self.data => {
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
                    .bytes_fast()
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
            // A definition gives the same converted value set to every atom that
            // names it, including atoms applied at a root. The conversion emits no
            // clause or fact. Competing definitions and reserved names stay out.
            K::DatatypeDefinition(d, r) if self.data && !vocab::is_reserved(d.as_str()) => {
                let Some(run) = &self.it.dt_run else {
                    return Err("an axiom Tier D does not take");
                };
                match super::dt_definition_matches(&run.defs, d, r, comparison_steps, &|| {
                    #[cfg(test)]
                    super::admission_test::hit(
                        super::admission_test::Point::TierDDefinitionComparePoll,
                    );
                    if (self.stop)() {
                        Err(super::Error::Cancelled)
                    } else {
                        Ok(())
                    }
                }) {
                    Ok(true) => {}
                    Ok(false) => return Err("an axiom Tier D does not take"),
                    Err(_) => {
                        self.halt = Some(Halt::Stopped);
                        return Err("cancelled");
                    }
                }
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
                    self.check_budget(vec_grow_for(&self.out.subs, 1))?;
                    self.out.subs.push((e, BOTTOM));
                }
                Ok(())
            }
            Err(why) => {
                if self.halt.is_some() {
                    return Err(why);
                }
                self.out.truncate(mark);
                self.sub(&[c], &[])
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
    /// the witness terms of each minimum's holder for a run without the root that counts
    /// a loop (item 1555), which a run that passed its bound with them goes without
    pub per_holder: bool,
    /// how far the automata that unfold the universals are reduced, as
    /// Levels below two are used by differential tests.
    pub automata: u8,
    /// the data restrictions and data axioms of a run whose data properties are all the
    /// datatype checker's, as atoms that [`super::dl_data`] relates (roadmap item 768)
    pub data: bool,
    /// Enable algebraic cardinality reasoning and compact encoding of large cardinalities (`n > MAX_MIN`).
    pub algebraic: bool,
    /// The guarded dispatch and the role schema that the run takes, as the bits of
    /// [`super::dl_absorb`]: the normalization reads the role schema's bit, and the index
    /// reads the others from [`DlAx::absorb`].
    pub absorb: u8,
}

impl Default for Allowed {
    fn default() -> Self {
        Allowed {
            counting: false,
            rooted: false,
            order: false,
            per_holder: true,
            automata: 2,
            data: false,
            algebraic: false,
            absorb: super::dl_absorb::process_mode(),
        }
    }
}

/// The normalization of a Tier D run: the axioms outside OWL 2 EL that it takes, with the
/// clauses of case analysis, after the EL axioms are in `ax`. `None` when it takes no axiom
/// that needs case analysis, or when the role inclusions are not regular or their automata
/// pass the limit, and then `ax` is as it was, the interner aside. The answer's flags say
/// which axioms were taken. A run that does not allow counting leaves the axioms that need
/// it out, as the normalization did before it counted.
#[cfg(test)]
pub fn normalize(
    axioms: &[&AxiomKind],
    it: &mut Interner,
    ax: &mut Axioms,
    limit: Option<usize>,
    stop: &dyn Fn() -> bool,
    allowed: Allowed,
) -> Result<Option<(Vec<bool>, DlAx)>, Halt> {
    normalize_core(
        axioms,
        it,
        ax,
        limit,
        stop,
        allowed,
        ORDER_RELATIONS,
        true,
        false,
        false,
    )
}

/// Like [`normalize`], when binary `EquivalentClasses(C ObjectOneOf(a₁ … aₖ))` member
/// assertions have already been emitted by the EL normalization so Tier D normalizes only
/// the residual `C ⊑ ObjectOneOf(a₁ … aₖ)` direction directly from the borrowed axiom.
pub fn normalize_split(
    axioms: &[&AxiomKind],
    it: &mut Interner,
    ax: &mut Axioms,
    limit: Option<usize>,
    stop: &dyn Fn() -> bool,
    allowed: Allowed,
) -> Result<Option<(Vec<bool>, DlAx)>, Halt> {
    normalize_core(
        axioms,
        it,
        ax,
        limit,
        stop,
        allowed,
        ORDER_RELATIONS,
        true,
        false,
        true,
    )
}

/// [`normalize`] with the most relations that [`number_order`] adds.
#[cfg(test)]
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
    per_holder: bool,
) -> Result<Option<(Vec<bool>, DlAx)>, Halt> {
    normalize_core(
        axioms,
        it,
        ax,
        limit,
        stop,
        allowed,
        relations,
        diagonals_allowed,
        per_holder,
        false,
    )
}

/// Core normalization shared by [`normalize`], [`normalize_split`], and [`normalize_within`].
#[allow(clippy::too_many_arguments)]
fn normalize_core(
    axioms: &[&AxiomKind],
    it: &mut Interner,
    ax: &mut Axioms,
    limit: Option<usize>,
    stop: &dyn Fn() -> bool,
    allowed: Allowed,
    relations: usize,
    diagonals_allowed: bool,
    per_holder: bool,
    split_named_one_of: bool,
) -> Result<Option<(Vec<bool>, DlAx)>, Halt> {
    if stop() {
        return Err(Halt::Stopped);
    }
    #[cfg(test)]
    if per_holder {
        emit_per_holder_phase(PerHolderPhase::AfterEntryPoll);
    }
    let mut work = 0usize;
    let mut budget = super::horn::PairBudget::new(limit, ax).pooled(it);
    if budget.is_bounded() {
        budget.init_baseline_poll(it, &mut |n| poll_work(&mut work, n, stop))?;
        #[cfg(test)]
        if per_holder {
            emit_per_holder_phase(PerHolderPhase::AfterBaselineInit);
        }
        let Some(taken_need) = axioms.len().checked_mul(std::mem::size_of::<bool>()) else {
            return Err(Halt::Memory(usize::MAX));
        };
        if let Err(h) = budget.check(it, taken_need) {
            if stop() {
                return Err(Halt::Stopped);
            }
            return Err(h);
        }
    }
    let mut taken = vec![false; axioms.len()];
    let taken_bytes = match vec_bytes(&taken) {
        Some(b) => b,
        None if budget.is_bounded() => return Err(Halt::Memory(usize::MAX)),
        None => usize::MAX,
    };
    budget.set_fixed(taken_bytes);
    if budget.is_bounded()
        && taken_bytes > axioms.len()
        && let Err(h) = budget.check(it, 0)
    {
        if stop() {
            return Err(Halt::Stopped);
        }
        return Err(h);
    }
    // individuals make the run rooted: those the EL part interned before the
    // normalization, and those the axioms outside it hold, anonymous ones among them
    let rooted = if allowed.rooted {
        if it.has_nominals() {
            true
        } else {
            let mut found = false;
            for k in axioms {
                if super::index::holds_individual_poll(k, &mut || poll_step(&mut work, stop))? {
                    found = true;
                    break;
                }
            }
            found
        }
    } else {
        false
    };
    let counting = if allowed.counting {
        let mut found = false;
        let mut ticks = Ticks { visited: 0, stop };
        #[cfg(test)]
        let mut probe_axioms = 0usize;
        for k in axioms {
            #[cfg(test)]
            if per_holder {
                probe_axioms += 1;
                emit_per_holder_phase(PerHolderPhase::CountingProbe(probe_axioms));
            }
            if axiom_counts_in(k, rooted, allowed.data, &mut ticks)? {
                found = true;
                break;
            }
        }
        found
    } else {
        false
    };
    // the per-holder witnesses of item 1555 have no order between the number restrictions,
    // whose names and blockers stand for witness classes disjoint everywhere
    let order = allowed.order && counting && !rooted && !per_holder;
    // Inverses append to the interner. Only the original prefix needs
    // visiting, and an existing pair needs no IRI copies.
    for i in 0..it.roles.len() {
        poll_step(&mut work, stop)?;
        if let RoleName::Object(p) = &it.roles[i]
            && it.inverse_role_id(p).is_none()
        {
            if budget.is_bounded() {
                budget.check(it, it.missing_role_growth(p).unwrap_or(usize::MAX))?;
            }
            it.role(RoleName::Inverse(p.clone()));
        }
    }
    let mut all = Out::default();
    let mut irreflexive = Vec::new();
    #[cfg(test)]
    if per_holder {
        emit_per_holder_phase(PerHolderPhase::RolePassEntry);
    }
    let mut card_atoms = (counting && allowed.algebraic).then(CardAtomInterner::default);
    for (i, k) in axioms.iter().enumerate() {
        poll_step(&mut work, stop)?;
        if !Norm::is_role_axiom(k) {
            continue;
        }
        if budget.is_bounded() {
            budget.check(it, it.scope_axiom_growth(k).unwrap_or(usize::MAX))?;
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
            per_holder,
            order,
            data: allowed.data,
            card_atoms: card_atoms.as_mut(),
            values: None,
            split_named_one_of,
            role_schema: allowed.absorb & super::dl_absorb::ROLE != 0,
            budget: Some(&mut budget),
            scratch_bytes: 0,
            stop,
            work: &mut work,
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
                let extra = all
                    .extend_overlap_bytes(&out)
                    .and_then(|g| out.bytes_fast().checked_add(g))
                    .unwrap_or(usize::MAX);
                budget.check(it, extra)?;
            }
            all.extend(out);
            if budget.is_bounded() {
                budget.set_accum(
                    all.bytes_fast()
                        .saturating_add(irreflexive.capacity().saturating_mul(size_of::<Role>()))
                        .saturating_add(card_atoms.as_ref().map_or(0, CardAtomInterner::bytes)),
                );
            }
            taken[i] = true;
        }
    }
    // item 1705: `all` holds the role axioms alone here, so its maxima are the
    // functional properties. A value case follows from a range and an enumeration, so
    // the class axioms that could be either are normalized first, and the cases read
    // only those that the run took. An axiom that the run leaves out is reported as
    // excluded and decides nothing.
    let mut values = ValueRanges::default();
    let mut sources: Vec<bool> = Vec::new();
    if rooted && counting && value_cases() {
        values = ValueRanges::functional(it, &all, &mut budget, &mut work, stop)?;
        budget.set_fixed(taken_bytes.saturating_add(values.bytes));
        if !values.functional.is_empty() {
            budget.check(it, axioms.len())?;
            sources.resize(axioms.len(), false);
            budget.set_fixed(
                taken_bytes
                    .saturating_add(values.bytes)
                    .saturating_add(sources.capacity()),
            );
            values.read(
                axioms,
                &taken,
                Some(&mut sources),
                it,
                ax,
                &mut budget,
                &mut work,
                stop,
            )?;
        }
    }
    let mut disjunctive = 0;
    #[cfg(test)]
    if per_holder {
        emit_per_holder_phase(PerHolderPhase::ClassPassEntry);
    }
    #[cfg(test)]
    let mut pass2_class_axioms = 0usize;
    let mut comparison_steps = 0;
    for early in [true, false] {
        if early && sources.is_empty() {
            continue;
        }
        for (i, k) in axioms.iter().enumerate() {
            poll_step(&mut work, stop)?;
            if taken[i] || Norm::is_role_axiom(k) {
                continue;
            }
            if early && !sources[i] {
                continue;
            }
            #[cfg(test)]
            if per_holder {
                pass2_class_axioms += 1;
                emit_per_holder_phase(PerHolderPhase::ClassAxiom(pass2_class_axioms));
            }
            // A data range is converted directly into the datatype table.
            // No fresh class needs an owned copy of its enumeration as a key.
            if !matches!(k, AxiomKind::DataPropertyRange(..)) {
                if budget.is_bounded() {
                    budget.check(it, it.scope_axiom_growth(k).unwrap_or(usize::MAX))?;
                }
                let scope = Scope::Dl(it.scope_axiom(k));
                it.begin_scope(scope);
            }
            let mut n = Norm {
                it,
                out: Out::default(),
                counting,
                rooted,
                diagonals_allowed,
                per_holder,
                order,
                data: allowed.data,
                card_atoms: card_atoms.as_mut(),
                values: Some(&values),
                split_named_one_of,
                role_schema: allowed.absorb & super::dl_absorb::ROLE != 0,
                budget: Some(&mut budget),
                scratch_bytes: 0,
                stop,
                work: &mut work,
                halt: None,
            };
            let ok = n.axiom(k, &mut comparison_steps).is_ok();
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
                    let extra = all
                        .extend_overlap_bytes(&out)
                        .and_then(|g| out.bytes_fast().checked_add(g))
                        .unwrap_or(usize::MAX);
                    budget.check(it, extra)?;
                }
                all.extend(out);
                if budget.is_bounded() {
                    budget.set_accum(
                        all.bytes_fast()
                            .saturating_add(
                                irreflexive.capacity().saturating_mul(size_of::<Role>()),
                            )
                            .saturating_add(card_atoms.as_ref().map_or(0, CardAtomInterner::bytes)),
                    );
                }
                taken[i] = true;
            }
        }
        if early {
            sources = Vec::new();
            budget.set_fixed(taken_bytes.saturating_add(values.bytes));
            values.read(axioms, &taken, None, it, ax, &mut budget, &mut work, stop)?;
            budget.set_fixed(taken_bytes.saturating_add(values.bytes));
        }
    }
    #[cfg(debug_assertions)]
    {
        let mut dbg_work = 0usize;
        let scanned = all.bytes_poll(&mut |_| poll_step(&mut dbg_work, stop))?;
        debug_assert_eq!(all.bytes_fast(), scanned);
    }
    let has_compact_min = all
        .card_premises
        .iter()
        .any(|p| p.kind == CardKind::Min && p.n > u64::from(MAX_MIN));
    if disjunctive == 0 && !has_compact_min {
        return Ok(None);
    }
    // The Nom rule is needed when nominals, inverses and upper bounds meet. A rooted run
    // with counting has it for its at-most restrictions (roadmap item 1283), which cover
    // negative cardinalities too since rooted normalization translates them to at-most
    // restrictions; keep the defensive check on `all.lazy`.
    let nom_built = counting;
    let needs_nom =
        rooted && all.inverse && ((!nom_built && !all.atmost.is_empty()) || !all.lazy.is_empty());
    let self_roles = if diagonals_allowed {
        active_self_roles(it, ax, &all, limit, taken_bytes, stop)?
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
            .card_premises
            .iter()
            .any(|p| p.kind == CardKind::Min && p.n > u64::from(MAX_MIN) && !rb.simple(p.role))
        || all.card_max0_roles.iter().any(|&r| !rb.simple(r))
        || all
            .rdis
            .iter()
            .any(|g| g.iter().any(|&(r, _)| !rb.simple(r)))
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
    // own neighbour. Such a run normalizes again with witness terms of each holder that
    // differ under it, as a rooted run's do (item 1555).
    let colours = self_count && !rooted && all.witnesses;
    let refused =
        needs_nom || non_simple || preserve_horn || self_roles.iter().any(|&r| !rb.simple(r));
    if colours || refused {
        drop(all);
        drop(irreflexive);
        drop(rb);
        drop(taken);
        drop(self_roles);
        drop(role_subs);
        drop(inv);
        // the retry starts from nothing, and this pass's lists are gone
        budget.set_fixed(0);
        budget.set_accum(0);
        drop(budget);
        if stop() {
            return Err(Halt::Stopped);
        }
        if !refused && allowed.per_holder {
            #[cfg(test)]
            emit_per_holder_phase(PerHolderPhase::RetryEntry {
                nodes_len: it.len(),
                core_bytes: it.core_bytes(),
            });
            if let Some(per) = normalize_core(
                axioms,
                it,
                ax,
                limit,
                stop,
                allowed,
                relations,
                true,
                true,
                split_named_one_of,
            )? {
                return Ok(Some(per));
            }
        }
        // An EL diagonal already blocked the old disjunctive route. Otherwise
        // retry that route and report exactly which extra axioms it leaves out.
        if !ax.reflexive.is_empty()
            || !active_self_roles(it, ax, &Out::default(), limit, 0, stop)?.is_empty()
        {
            return Ok(None);
        }
        return normalize_core(
            axioms,
            it,
            ax,
            limit,
            stop,
            allowed,
            relations,
            false,
            false,
            split_named_one_of,
        );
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
    // Pre-intern signed filler-cube existentials (positive singletons, pairs, triples,
    // 4-tuples, TBox conjunctions, and signed cubes with negated atoms `¬D` when upper bounds
    // or negations exist) for roles carrying compact minima, admitting all staging maps,
    // interner nodes, disjointness pairs, and output list growth through `budget` BEFORE allocation.
    let mut subset_exists: Vec<super::dl_card::SignedOverlap> = Vec::new();
    let mut subset_inner_bytes = 0usize;
    let mut subset_bytes = 0usize;
    if let Some(atoms) = card_atoms.as_ref()
        && !all.card_premises.is_empty()
    {
        use super::dl_card::{SignedOverlap, hash_table_bytes};
        fn filler_has_not(expr: &FillerExpr) -> bool {
            match expr {
                FillerExpr::Top | FillerExpr::Bot | FillerExpr::Atom(_) => false,
                FillerExpr::Not(_) => true,
                FillerExpr::And(ps) | FillerExpr::Or(ps) => ps.iter().any(filler_has_not),
            }
        }
        fn collect_not_atoms(expr: &FillerExpr, under_not: bool, out: &mut Vec<u32>) {
            match expr {
                FillerExpr::Top | FillerExpr::Bot => {}
                FillerExpr::Atom(a) => {
                    if under_not {
                        out.push(*a);
                    }
                }
                FillerExpr::Not(inner) => collect_not_atoms(inner, true, out),
                FillerExpr::And(ps) | FillerExpr::Or(ps) => {
                    for p in ps {
                        collect_not_atoms(p, under_not, out);
                    }
                }
            }
        }
        let max_roles = all
            .card_premises
            .len()
            .saturating_add(all.card_universals.len())
            .saturating_add(all.card_ranges.len())
            .saturating_add(role_subs.len());
        let conj_count = it
            .nodes
            .iter()
            .filter(|n| matches!(n, Node::Conj(..)))
            .count();
        let mut staging_bytes = hash_table_bytes(max_roles, size_of::<(Role, Vec<(u32, Ex)>)>())
            .saturating_add(hash_table_bytes(max_roles, size_of::<Role>()))
            .saturating_add(hash_table_bytes(
                atoms.atom_to_ex.len(),
                size_of::<(u32, Ex)>(),
            ))
            .saturating_add(conj_count.saturating_mul(size_of::<Ex>()));
        if budget.is_bounded() {
            budget.check(it, staging_bytes)?;
        }

        let mut role_atoms: FxHashMap<Role, Vec<(u32, Ex)>> = FxHashMap::default();
        let mut role_has_large_min: FxHashSet<Role> = FxHashSet::default();
        let mut role_atom_inner_bytes = 0usize;
        let mut global_neg_atoms: FxHashSet<u32> = FxHashSet::default();
        for &naid in &atoms.nominal_atoms {
            global_neg_atoms.insert(naid);
        }
        for p in &all.card_premises {
            if !rb.simple(p.role) {
                continue;
            }
            if p.kind == CardKind::Min && p.n > u64::from(MAX_MIN) {
                role_has_large_min.insert(p.role);
            }
            let mut ids = Vec::new();
            p.filler.collect_atoms(&mut ids);
            if p.kind == CardKind::Max && !matches!(p.filler, FillerExpr::Top) {
                for &aid in &ids {
                    global_neg_atoms.insert(aid);
                }
            } else if filler_has_not(&p.filler) {
                let mut nids = Vec::new();
                collect_not_atoms(&p.filler, false, &mut nids);
                for aid in nids {
                    global_neg_atoms.insert(aid);
                }
            }
            let entry = role_atoms.entry(p.role).or_default();
            for aid in ids {
                if let Some(Some(ex)) = atoms.atom_to_ex.get(aid as usize)
                    && *ex != TOP
                    && *ex != BOTTOM
                    && !entry.iter().any(|&(a, _)| a == aid)
                {
                    if budget.is_bounded() && entry.len() == entry.capacity() {
                        let grow = vec_grow_for(entry, 1).unwrap_or(usize::MAX);
                        budget.check(
                            it,
                            staging_bytes
                                .saturating_add(role_atom_inner_bytes)
                                .saturating_add(grow),
                        )?;
                    }
                    let before = entry.capacity();
                    entry.push((aid, *ex));
                    let added = entry
                        .capacity()
                        .saturating_sub(before)
                        .saturating_mul(size_of::<(u32, Ex)>());
                    role_atom_inner_bytes = role_atom_inner_bytes.saturating_add(added);
                }
            }
        }
        // Include superroles and subroles of roles with large minima so range/universal/subrole
        // atoms propagate across the connected role hierarchy.
        let mut expanded = true;
        while expanded {
            expanded = false;
            for &(sub_r, sup_r) in &role_subs {
                if role_has_large_min.contains(&sub_r)
                    && rb.simple(sup_r)
                    && role_has_large_min.insert(sup_r)
                {
                    expanded = true;
                }
                if role_has_large_min.contains(&sup_r)
                    && rb.simple(sub_r)
                    && role_has_large_min.insert(sub_r)
                {
                    expanded = true;
                }
            }
        }
        // Propagate tracked atoms downward from superroles to subroles in `role_has_large_min`
        // so subrole overlap regions (e.g. `s ⊑ r` with `≥100 r.B` and `s(a, b), ¬B(b)`) stay covered.
        let mut atom_expanded = true;
        while atom_expanded {
            atom_expanded = false;
            for &(sub_r, sup_r) in &role_subs {
                if !role_has_large_min.contains(&sub_r) || !role_has_large_min.contains(&sup_r) {
                    continue;
                }
                let Some(sup_atoms) = role_atoms.get(&sup_r).cloned() else {
                    continue;
                };
                let entry = role_atoms.entry(sub_r).or_default();
                for (aid, ex) in sup_atoms {
                    if !entry.iter().any(|&(a, _)| a == aid) {
                        if budget.is_bounded() && entry.len() == entry.capacity() {
                            let grow = vec_grow_for(entry, 1).unwrap_or(usize::MAX);
                            budget.check(
                                it,
                                staging_bytes
                                    .saturating_add(role_atom_inner_bytes)
                                    .saturating_add(grow),
                            )?;
                        }
                        let before = entry.capacity();
                        entry.push((aid, ex));
                        let added = entry
                            .capacity()
                            .saturating_sub(before)
                            .saturating_mul(size_of::<(u32, Ex)>());
                        role_atom_inner_bytes = role_atom_inner_bytes.saturating_add(added);
                        atom_expanded = true;
                    }
                }
            }
        }
        for &(_, r, ref expr) in &all.card_universals {
            if !role_has_large_min.contains(&r) {
                continue;
            }
            let mut ids = Vec::new();
            expr.collect_atoms(&mut ids);
            for &aid in &ids {
                global_neg_atoms.insert(aid);
            }
            let entry = role_atoms.entry(r).or_default();
            for aid in ids {
                if let Some(Some(ex)) = atoms.atom_to_ex.get(aid as usize)
                    && *ex != TOP
                    && *ex != BOTTOM
                    && !entry.iter().any(|&(a, _)| a == aid)
                {
                    if budget.is_bounded() && entry.len() == entry.capacity() {
                        let grow = vec_grow_for(entry, 1).unwrap_or(usize::MAX);
                        budget.check(
                            it,
                            staging_bytes
                                .saturating_add(role_atom_inner_bytes)
                                .saturating_add(grow),
                        )?;
                    }
                    let before = entry.capacity();
                    entry.push((aid, *ex));
                    let added = entry
                        .capacity()
                        .saturating_sub(before)
                        .saturating_mul(size_of::<(u32, Ex)>());
                    role_atom_inner_bytes = role_atom_inner_bytes.saturating_add(added);
                }
            }
        }
        for &(r, ref expr) in &all.card_ranges {
            if !role_has_large_min.contains(&r) {
                continue;
            }
            let mut ids = Vec::new();
            expr.collect_atoms(&mut ids);
            if filler_has_not(expr) {
                let mut nids = Vec::new();
                collect_not_atoms(expr, false, &mut nids);
                for aid in nids {
                    global_neg_atoms.insert(aid);
                }
            }
            let entry = role_atoms.entry(r).or_default();
            for aid in ids {
                if let Some(Some(ex)) = atoms.atom_to_ex.get(aid as usize)
                    && *ex != TOP
                    && *ex != BOTTOM
                    && !entry.iter().any(|&(a, _)| a == aid)
                {
                    if budget.is_bounded() && entry.len() == entry.capacity() {
                        let grow = vec_grow_for(entry, 1).unwrap_or(usize::MAX);
                        budget.check(
                            it,
                            staging_bytes
                                .saturating_add(role_atom_inner_bytes)
                                .saturating_add(grow),
                        )?;
                    }
                    let before = entry.capacity();
                    entry.push((aid, *ex));
                    let added = entry
                        .capacity()
                        .saturating_sub(before)
                        .saturating_mul(size_of::<(u32, Ex)>());
                    role_atom_inner_bytes = role_atom_inner_bytes.saturating_add(added);
                }
            }
        }
        staging_bytes = staging_bytes.saturating_add(role_atom_inner_bytes);
        // Admit `sorted_roles` alongside `role_atoms` before consuming `role_atoms`.
        let sorted_vec_bytes = role_atoms
            .len()
            .saturating_mul(size_of::<(Role, Vec<(u32, Ex)>)>());
        staging_bytes = staging_bytes.saturating_add(sorted_vec_bytes);
        if budget.is_bounded() {
            budget.check(it, staging_bytes)?;
        }

        // Collect existing higher-arity conjunctions from `it.nodes` for TBox-mentioned overlaps.
        let mut existing_conjs: Vec<Ex> = Vec::with_capacity(conj_count);
        for (idx, node) in it.nodes.iter().enumerate() {
            if matches!(node, Node::Conj(..)) {
                existing_conjs.push(idx as Ex);
            }
        }

        // Fresh disjoint complement classes `NotA` (with `Disjoint(A, NotA)`) allocated lazily
        // for signed cubes when a role with a compact minimum also sees upper bounds or negations.
        // Keep `budget`'s accumulated output bytes in sync after every `all.push_disjoint` so
        // subsequent complement and signed-cube checks include all retained disjointness buffers
        // and charge old + prospective outer capacity together on growth.
        let base_non_out_accum = irreflexive
            .capacity()
            .saturating_mul(size_of::<Role>())
            .saturating_add(atoms.bytes());
        let mut not_class_for_atom: FxHashMap<u32, Ex> = FxHashMap::default();
        let mut get_or_make_not_class = |it: &mut Interner,
                                         all: &mut Out,
                                         budget: &mut super::horn::PairBudget,
                                         subset_bytes: usize,
                                         extra_staging: usize,
                                         aid: u32,
                                         atom_ex: Ex|
         -> Result<Ex, Halt> {
            if let Some(&nx) = not_class_for_atom.get(&aid) {
                return Ok(nx);
            }
            if stop() {
                return Err(Halt::Stopped);
            }
            if budget.is_bounded() {
                let fc_g = it.fresh_class_growth().unwrap_or(usize::MAX);
                let dj_g = vec_grow_for(&all.disjoint, 1).unwrap_or(usize::MAX);
                let pair_g = 24usize.saturating_add(2usize.saturating_mul(size_of::<Ex>()));
                budget.check(
                    it,
                    staging_bytes
                        .saturating_add(extra_staging)
                        .saturating_add(subset_bytes)
                        .saturating_add(fc_g)
                        .saturating_add(dj_g)
                        .saturating_add(pair_g),
                )?;
            }
            let nx = it.fresh_class();
            all.push_disjoint(vec![atom_ex, nx]);
            if budget.is_bounded() {
                budget.set_accum(all.bytes_fast().saturating_add(base_non_out_accum));
            }
            not_class_for_atom.insert(aid, nx);
            Ok(nx)
        };

        let mut push_subset = |it: &mut Interner,
                               budget: &mut super::horn::PairBudget,
                               subset_bytes: &mut usize,
                               r: Role,
                               pos_subset: Vec<u32>,
                               neg_subset: Vec<u32>,
                               exes: &[Ex],
                               extra_staging: usize|
         -> Result<(), Halt> {
            if stop() {
                return Err(Halt::Stopped);
            }
            let inner_g = pos_subset
                .capacity()
                .saturating_add(neg_subset.capacity())
                .saturating_mul(size_of::<u32>());
            let base = staging_bytes
                .saturating_add(extra_staging)
                .saturating_add(*subset_bytes)
                .saturating_add(inner_g);
            // Admit interner node growth for each binary `conj` + final `Exist` + vector growth.
            let mut acc = exes[0];
            for &next_ex in &exes[1..] {
                if budget.is_bounded() {
                    let g = it
                        .node_growth_checked(&Node::Conj(acc.min(next_ex), acc.max(next_ex)))
                        .unwrap_or(usize::MAX);
                    budget.check(it, base.saturating_add(g))?;
                }
                acc = it.conj(acc, next_ex);
            }
            if budget.is_bounded() {
                let node_g = it
                    .node_growth_checked(&Node::Exist(r, acc))
                    .unwrap_or(usize::MAX);
                let vec_g = vec_grow_for(&subset_exists, 1).unwrap_or(usize::MAX);
                budget.check(it, base.saturating_add(node_g).saturating_add(vec_g))?;
            }
            let exist = it.node(Node::Exist(r, acc));
            subset_exists.push((r, pos_subset, neg_subset, exist));
            subset_inner_bytes = subset_inner_bytes.saturating_add(inner_g);
            *subset_bytes = subset_exists
                .capacity()
                .saturating_mul(size_of::<SignedOverlap>())
                .saturating_add(subset_inner_bytes);
            Ok(())
        };

        let mut sorted_roles: Vec<(Role, Vec<(u32, Ex)>)> = role_atoms.into_iter().collect();
        sorted_roles.sort_unstable_by_key(|&(r, _)| r);
        for (r, mut list) in sorted_roles {
            if !role_has_large_min.contains(&r) || list.is_empty() {
                continue;
            }
            list.sort_unstable_by_key(|&(aid, _)| aid);
            // 1. Singletons (up to 16 atoms; already unique because `list` is sorted and deduped).
            if list.len() <= 16 {
                for &(a1, ex1) in &list {
                    push_subset(
                        it,
                        &mut budget,
                        &mut subset_bytes,
                        r,
                        vec![a1],
                        Vec::new(),
                        &[ex1],
                        0,
                    )?;
                }
            }
            // 2. Pairs (up to 12 atoms; `i < j` guarantees unique sorted pairs).
            if list.len() >= 2 && list.len() <= 12 {
                for i in 0..list.len() {
                    for j in (i + 1)..list.len() {
                        let (a1, ex1) = list[i];
                        let (a2, ex2) = list[j];
                        push_subset(
                            it,
                            &mut budget,
                            &mut subset_bytes,
                            r,
                            vec![a1, a2],
                            Vec::new(),
                            &[ex1, ex2],
                            0,
                        )?;
                    }
                }
            }
            // 3. Triples (up to 8 atoms; `i < j < k` guarantees unique sorted triples).
            if list.len() >= 3 && list.len() <= 8 {
                for i in 0..list.len() {
                    for j in (i + 1)..list.len() {
                        for k in (j + 1)..list.len() {
                            let (a1, ex1) = list[i];
                            let (a2, ex2) = list[j];
                            let (a3, ex3) = list[k];
                            push_subset(
                                it,
                                &mut budget,
                                &mut subset_bytes,
                                r,
                                vec![a1, a2, a3],
                                Vec::new(),
                                &[ex1, ex2, ex3],
                                0,
                            )?;
                        }
                    }
                }
            }
            // 4. 4-tuples (up to 6 atoms, at most C(6, 4) = 15 subsets; `i < j < k < l` unique).
            if list.len() >= 4 && list.len() <= 6 {
                for i in 0..list.len() {
                    for j in (i + 1)..list.len() {
                        for k in (j + 1)..list.len() {
                            for l in (k + 1)..list.len() {
                                let (a1, ex1) = list[i];
                                let (a2, ex2) = list[j];
                                let (a3, ex3) = list[k];
                                let (a4, ex4) = list[l];
                                push_subset(
                                    it,
                                    &mut budget,
                                    &mut subset_bytes,
                                    r,
                                    vec![a1, a2, a3, a4],
                                    Vec::new(),
                                    &[ex1, ex2, ex3, ex4],
                                    0,
                                )?;
                            }
                        }
                    }
                }
            }
            // 5. Higher-arity conjunctions already present in the TBox over tracked atoms on `r`.
            let min_extra_arity = if list.len() <= 6 { 5 } else { 4 };
            if list.len() >= min_extra_arity && !existing_conjs.is_empty() {
                let mut extra_stage = hash_table_bytes(list.len(), size_of::<(Ex, u32)>());
                if budget.is_bounded() {
                    budget.check(
                        it,
                        staging_bytes
                            .saturating_add(subset_bytes)
                            .saturating_add(extra_stage),
                    )?;
                }
                let ex_map: FxHashMap<Ex, u32> = list.iter().map(|&(a, e)| (e, a)).collect();
                let mut seen_4plus: FxHashSet<Vec<u32>> = FxHashSet::default();
                let mut seen_4plus_bytes = 0usize;
                for &conj_ex in &existing_conjs {
                    let mut leaves = Vec::new();
                    let mut stack = vec![conj_ex];
                    let mut all_tracked = true;
                    while let Some(u) = stack.pop() {
                        match it.nodes[u as usize] {
                            Node::Conj(a, b) => {
                                stack.push(a);
                                stack.push(b);
                            }
                            _ => {
                                if let Some(&aid) = ex_map.get(&u) {
                                    leaves.push((aid, u));
                                } else {
                                    all_tracked = false;
                                    break;
                                }
                            }
                        }
                    }
                    if all_tracked && leaves.len() >= min_extra_arity {
                        leaves.sort_unstable_by_key(|&(aid, _)| aid);
                        leaves.dedup_by_key(|x| x.0);
                        let sub: Vec<u32> = leaves.iter().map(|&(a, _)| a).collect();
                        let exes: Vec<Ex> = leaves.iter().map(|&(_, e)| e).collect();
                        if sub.len() >= min_extra_arity && !seen_4plus.contains(&sub) {
                            let key_add = sub
                                .capacity()
                                .saturating_mul(size_of::<u32>())
                                .saturating_add(
                                    hash_table_bytes(
                                        seen_4plus.len().saturating_add(1),
                                        size_of::<Vec<u32>>(),
                                    )
                                    .saturating_sub(
                                        hash_table_bytes(seen_4plus.len(), size_of::<Vec<u32>>()),
                                    ),
                                );
                            if budget.is_bounded() {
                                budget.check(
                                    it,
                                    staging_bytes
                                        .saturating_add(subset_bytes)
                                        .saturating_add(extra_stage)
                                        .saturating_add(seen_4plus_bytes)
                                        .saturating_add(key_add),
                                )?;
                            }
                            seen_4plus.insert(sub.clone());
                            seen_4plus_bytes = seen_4plus_bytes.saturating_add(key_add);
                            extra_stage = extra_stage.saturating_add(key_add);
                            push_subset(
                                it,
                                &mut budget,
                                &mut subset_bytes,
                                r,
                                sub,
                                Vec::new(),
                                &exes,
                                extra_stage,
                            )?;
                        }
                    }
                }
            }
            // 6. Signed cubes `(pos, neg)` with non-empty `neg` when upper bounds, universals,
            // nominals, or negated fillers exist on atoms of `r`.
            let any_max_or_neg = !global_neg_atoms.is_empty()
                || all.card_premises.iter().any(|p| p.kind == CardKind::Max);
            if any_max_or_neg {
                if list.len() <= 4 {
                    let k = list.len();
                    let cube_scratch = k.saturating_mul(size_of::<Ex>()).saturating_mul(2);
                    if budget.is_bounded() {
                        budget.check(
                            it,
                            staging_bytes
                                .saturating_add(subset_bytes)
                                .saturating_add(cube_scratch),
                        )?;
                    }
                    let mut not_exes = Vec::with_capacity(k);
                    let mut exes = Vec::with_capacity(k);
                    for &(aid, ex) in &list {
                        let nx = get_or_make_not_class(
                            it,
                            &mut all,
                            &mut budget,
                            subset_bytes,
                            cube_scratch,
                            aid,
                            ex,
                        )?;
                        not_exes.push(nx);
                    }
                    let total_states = 3usize.pow(k as u32);
                    for state in 1..total_states {
                        let mut s = state;
                        let mut pos_len = 0usize;
                        let mut neg_len = 0usize;
                        for _ in 0..k {
                            let digit = s % 3;
                            s /= 3;
                            if digit == 1 {
                                pos_len += 1;
                            } else if digit == 2 {
                                neg_len += 1;
                            }
                        }
                        if neg_len == 0 {
                            continue;
                        }
                        let pair_scratch = pos_len
                            .saturating_add(neg_len)
                            .saturating_mul(size_of::<u32>());
                        if budget.is_bounded() {
                            budget.check(
                                it,
                                staging_bytes
                                    .saturating_add(subset_bytes)
                                    .saturating_add(cube_scratch)
                                    .saturating_add(pair_scratch),
                            )?;
                        }
                        let mut pos = Vec::with_capacity(pos_len);
                        let mut neg = Vec::with_capacity(neg_len);
                        exes.clear();
                        let mut s = state;
                        for idx in 0..k {
                            let digit = s % 3;
                            s /= 3;
                            let (aid, ex) = list[idx];
                            if digit == 1 {
                                pos.push(aid);
                                exes.push(ex);
                            } else if digit == 2 {
                                neg.push(aid);
                                exes.push(not_exes[idx]);
                            }
                        }
                        push_subset(
                            it,
                            &mut budget,
                            &mut subset_bytes,
                            r,
                            pos,
                            neg,
                            &exes,
                            cube_scratch,
                        )?;
                    }
                } else if list.len() <= 8 {
                    let nk = list
                        .iter()
                        .filter(|&&(aid, _)| global_neg_atoms.contains(&aid))
                        .count();
                    if nk > 0 && nk <= 3 {
                        let branch_scratch = nk
                            .saturating_mul(size_of::<(u32, Ex)>())
                            .saturating_add(nk.saturating_mul(size_of::<Ex>()).saturating_mul(2))
                            .saturating_add(nk.saturating_mul(size_of::<u32>()))
                            .saturating_add(list.len().saturating_mul(size_of::<(u32, Ex)>()))
                            .saturating_add(nk.saturating_add(2).saturating_mul(size_of::<Ex>()));
                        if budget.is_bounded() {
                            budget.check(
                                it,
                                staging_bytes
                                    .saturating_add(subset_bytes)
                                    .saturating_add(branch_scratch),
                            )?;
                        }
                        let mut neg_list: Vec<(u32, Ex)> = Vec::with_capacity(nk);
                        for &(aid, ex) in &list {
                            if global_neg_atoms.contains(&aid) {
                                neg_list.push((aid, ex));
                            }
                        }
                        let mut not_exes = Vec::with_capacity(nk);
                        for &(aid, ex) in &neg_list {
                            let nx = get_or_make_not_class(
                                it,
                                &mut all,
                                &mut budget,
                                subset_bytes,
                                branch_scratch,
                                aid,
                                ex,
                            )?;
                            not_exes.push(nx);
                        }
                        let mut neg_base: Vec<u32> = Vec::with_capacity(nk);
                        let mut neg_ex_base: Vec<Ex> = Vec::with_capacity(nk);
                        let mut pos_cands: Vec<(u32, Ex)> = Vec::with_capacity(list.len());
                        let mut exes: Vec<Ex> = Vec::with_capacity(2 + nk);
                        for nmask in 1u32..(1u32 << nk) {
                            neg_base.clear();
                            neg_ex_base.clear();
                            for b in 0..nk {
                                if (nmask >> b) & 1 != 0 {
                                    neg_base.push(neg_list[b].0);
                                    neg_ex_base.push(not_exes[b]);
                                }
                            }
                            pos_cands.clear();
                            for &(aid, ex) in &list {
                                if !neg_base.contains(&aid) {
                                    pos_cands.push((aid, ex));
                                }
                            }
                            let neg_clone_bytes = neg_base.len().saturating_mul(size_of::<u32>());
                            // 0 positive atoms: `( [], neg )`
                            if budget.is_bounded() {
                                budget.check(
                                    it,
                                    staging_bytes
                                        .saturating_add(subset_bytes)
                                        .saturating_add(branch_scratch)
                                        .saturating_add(neg_clone_bytes),
                                )?;
                            }
                            let mut neg_copy = Vec::with_capacity(neg_base.len());
                            neg_copy.extend_from_slice(&neg_base);
                            push_subset(
                                it,
                                &mut budget,
                                &mut subset_bytes,
                                r,
                                Vec::new(),
                                neg_copy,
                                &neg_ex_base,
                                branch_scratch,
                            )?;
                            // 1 positive atom: `( [a1], neg )`
                            for &(a1, ex1) in &pos_cands {
                                let pair_bytes = neg_clone_bytes.saturating_add(size_of::<u32>());
                                if budget.is_bounded() {
                                    budget.check(
                                        it,
                                        staging_bytes
                                            .saturating_add(subset_bytes)
                                            .saturating_add(branch_scratch)
                                            .saturating_add(pair_bytes),
                                    )?;
                                }
                                exes.clear();
                                exes.push(ex1);
                                exes.extend_from_slice(&neg_ex_base);
                                let mut neg_copy = Vec::with_capacity(neg_base.len());
                                neg_copy.extend_from_slice(&neg_base);
                                push_subset(
                                    it,
                                    &mut budget,
                                    &mut subset_bytes,
                                    r,
                                    vec![a1],
                                    neg_copy,
                                    &exes,
                                    branch_scratch,
                                )?;
                            }
                            // 2 positive atoms: `( [a1, a2], neg )`
                            for i in 0..pos_cands.len() {
                                for j in (i + 1)..pos_cands.len() {
                                    let (a1, ex1) = pos_cands[i];
                                    let (a2, ex2) = pos_cands[j];
                                    let pair_bytes = neg_clone_bytes
                                        .saturating_add(2usize.saturating_mul(size_of::<u32>()));
                                    if budget.is_bounded() {
                                        budget.check(
                                            it,
                                            staging_bytes
                                                .saturating_add(subset_bytes)
                                                .saturating_add(branch_scratch)
                                                .saturating_add(pair_bytes),
                                        )?;
                                    }
                                    exes.clear();
                                    exes.push(ex1);
                                    exes.push(ex2);
                                    exes.extend_from_slice(&neg_ex_base);
                                    let mut neg_copy = Vec::with_capacity(neg_base.len());
                                    neg_copy.extend_from_slice(&neg_base);
                                    push_subset(
                                        it,
                                        &mut budget,
                                        &mut subset_bytes,
                                        r,
                                        vec![a1, a2],
                                        neg_copy,
                                        &exes,
                                        branch_scratch,
                                    )?;
                                }
                            }
                        }
                    }
                }
            }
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
    // Keep only algebraic cardinality premises/targets on simple roles and package
    // universal/range fillers, nominal capacities, and pre-interned overlap existentials.
    let card = if let Some(atoms) = card_atoms {
        let mut premises = std::mem::take(&mut all.card_premises);
        let mut targets = std::mem::take(&mut all.card_targets);
        let universals = std::mem::take(&mut all.card_universals);
        let ranges = std::mem::take(&mut all.card_ranges);
        premises.retain(|p| rb.simple(p.role));
        targets.retain(|t| rb.simple(t.query.role()));
        let mut nominal_atoms = atoms.nominal_atoms;
        nominal_atoms.sort_unstable();
        nominal_atoms.dedup();
        CardAx {
            premises,
            targets,
            universals,
            ranges,
            atom_to_ex: atoms.atom_to_ex,
            nominal_atoms,
            subset_exists,
        }
    } else {
        CardAx::default()
    };
    drop(rb);
    let self_counts = if diagonal_rules {
        #[cfg(test)]
        if per_holder {
            emit_per_holder_phase(PerHolderPhase::BeforeDiagonalRules);
        }
        DiagonalRules::add(
            it,
            ax,
            &all,
            &seen,
            &inv,
            self_count,
            limit,
            taken_bytes,
            stop,
        )?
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
        order,
        blockers,
        skip_weaken,
        least: all
            .least
            .iter()
            .map(|l| (l.0, (!spared.contains(&l.0)).then_some(l.1)))
            .collect(),
        self_counts,
        card,
        per_holder,
        absorb: allowed.absorb,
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

/// Whether `k` contains a compact object minimum/exact cardinality (`n > MAX_MIN`) that
/// Tier D algebraic cardinality handles.
pub(super) fn has_compact_min_card(k: &AxiomKind) -> bool {
    let mut stack: Vec<&ClassExpression> = Vec::new();
    match k {
        AxiomKind::SubClassOf(a, b) => {
            stack.push(a);
            stack.push(b);
        }
        AxiomKind::EquivalentClasses(cs) => stack.extend(cs.iter()),
        AxiomKind::DisjointClasses(cs) | AxiomKind::DisjointUnion(_, cs) => stack.extend(cs.iter()),
        AxiomKind::ObjectPropertyDomain(_, c)
        | AxiomKind::ObjectPropertyRange(_, c)
        | AxiomKind::DataPropertyDomain(_, c)
        | AxiomKind::ClassAssertion(c, _)
        | AxiomKind::HasKey(c, _, _) => stack.push(c),
        _ => return false,
    }
    let mut steps = 0usize;
    while let Some(c) = stack.pop() {
        steps += 1;
        if steps > 4096 {
            return false;
        }
        match c {
            ClassExpression::ObjectMinCardinality(n, _, f)
            | ClassExpression::ObjectExactCardinality(n, _, f) => {
                if *n > MAX_MIN {
                    return true;
                }
                if let Some(f) = f {
                    stack.push(f);
                }
            }
            ClassExpression::ObjectIntersectionOf(cs) | ClassExpression::ObjectUnionOf(cs) => {
                stack.extend(cs.iter());
            }
            ClassExpression::ObjectComplementOf(f)
            | ClassExpression::ObjectSomeValuesFrom(_, f)
            | ClassExpression::ObjectAllValuesFrom(_, f) => stack.push(f),
            ClassExpression::ObjectMaxCardinality(_, _, Some(f)) => stack.push(f),
            _ => {}
        }
    }
    false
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
    extra_live: usize,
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
            reads = reads.saturating_add(n);
            if reads >= 256 {
                reads %= 256;
                if stop() {
                    return Err(Halt::Stopped);
                }
            }
            Ok(())
        };
        let used = it
            .core_bytes()
            .saturating_add(it.dt_run_static_bytes_poll(&mut || tick(1))?)
            .saturating_add(it.dt_run_memo_bytes())
            .saturating_add(ax.bytes_poll(&mut tick)?)
            .saturating_add(out.bytes_poll(&mut tick)?)
            .saturating_add(extra_live)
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
    disjoint: &'a mut Vec<Vec<Ex>>,
    disjoint_inner: usize,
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
        extra_live: usize,
        stop: &dyn Fn() -> bool,
    ) -> Result<Vec<(Role, Ex, Ex)>, Halt> {
        let mut reads = 0usize;
        let mut tick = |n: usize| {
            reads = reads.saturating_add(n);
            if reads >= 256 {
                reads %= 256;
                if stop() {
                    return Err(Halt::Stopped);
                }
            }
            Ok(())
        };
        let mut disjoint_inner = 0usize;
        if limit.is_some() {
            for d in &ax.disjoint {
                tick(1)?;
                disjoint_inner = disjoint_inner.saturating_add(24 + d.capacity() * 4);
            }
        }
        let baseline = if limit.is_some() {
            ax.bytes_poll(&mut tick)?
                .saturating_sub(ax.subs.capacity() * 8)
                .saturating_sub(ax.disjoint.capacity() * 24)
                .saturating_sub(disjoint_inner)
                .saturating_add(out.bytes_poll(&mut tick)?)
                .saturating_add(super::dl_clause::hash_table_bytes(
                    seen.capacity(),
                    std::mem::size_of::<(Ex, bool)>(),
                ))
                .saturating_add(it.dt_run_static_bytes_poll(&mut || tick(1))?)
                .saturating_add(extra_live)
        } else {
            0
        };
        let mut rules = DiagonalRules {
            it,
            subs: &mut ax.subs,
            disjoint: &mut ax.disjoint,
            disjoint_inner,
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
        for group in &out.rdis {
            tick(1 + group.len())?;
            let proj_bytes = group.len().checked_mul(std::mem::size_of::<(Ex, bool)>());
            rules.check(proj_bytes)?;
            let mut projected: Vec<(Ex, bool)> = Vec::with_capacity(group.len());
            let prev_held = rules.held;
            rules.held = rules.held.saturating_add(
                projected
                    .capacity()
                    .saturating_mul(std::mem::size_of::<(Ex, bool)>()),
            );
            for &(r, rep) in group {
                tick(1)?;
                let d = rules.diagonal(r)?;
                projected.push((d, rep));
            }
            super::dl_rules::sort_polled(&mut projected, &mut tick)?;
            let mut write = 0usize;
            for read in 0..projected.len() {
                let (d, rep) = projected[read];
                if write > 0 && projected[write - 1].0 == d {
                    projected[write - 1].1 = true;
                } else {
                    projected[write] = (d, rep);
                    write += 1;
                }
            }
            projected.truncate(write);
            let mut non_rep = 0usize;
            for &(d, rep) in &projected {
                tick(1)?;
                if rep {
                    rules.include(d, BOTTOM)?;
                } else {
                    non_rep += 1;
                }
            }
            if non_rep >= 2 {
                let set_bytes = non_rep.checked_mul(std::mem::size_of::<Ex>());
                let outer_grow = super::dl_clause::vec_grow_bound(rules.disjoint);
                rules.check(
                    set_bytes
                        .and_then(|s| s.checked_add(24))
                        .and_then(|s| s.checked_add(outer_grow?)),
                )?;
                let mut set: Vec<Ex> = Vec::with_capacity(non_rep);
                for &(d, rep) in &projected {
                    if !rep {
                        set.push(d);
                    }
                }
                rules.disjoint_inner = rules
                    .disjoint_inner
                    .saturating_add(24 + set.capacity().saturating_mul(4));
                rules.disjoint.push(set);
            }
            drop(projected);
            rules.held = prev_held;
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
        let used = extra
            .and_then(|e| self.baseline.checked_add(e))
            .and_then(|u| u.checked_add(self.it.core_bytes()))
            .and_then(|u| u.checked_add(self.it.dt_run_memo_bytes()))
            .and_then(|u| {
                u.checked_add(
                    self.subs
                        .capacity()
                        .checked_mul(std::mem::size_of::<(Ex, Ex)>())?,
                )
            })
            .and_then(|u| {
                u.checked_add(
                    self.disjoint
                        .capacity()
                        .checked_mul(std::mem::size_of::<Vec<Ex>>())?,
                )
            })
            .and_then(|u| u.checked_add(self.disjoint_inner))
            .and_then(|u| u.checked_add(self.held));
        match used {
            Some(used) if used <= limit => Ok(()),
            Some(used) => Err(Halt::Memory(used)),
            None => Err(Halt::Memory(usize::MAX)),
        }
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
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PerHolderPhase {
    RetryEntry { nodes_len: usize, core_bytes: usize },
    AfterEntryPoll,
    AfterBaselineInit,
    CountingProbe(usize),
    RolePassEntry,
    ClassPassEntry,
    ClassAxiom(usize),
    BeforeDiagonalRules,
}

#[cfg(test)]
type PerHolderPhaseHook = Box<dyn FnMut(PerHolderPhase)>;

#[cfg(test)]
thread_local! {
    static PER_HOLDER_PHASE_HOOK: std::cell::RefCell<Option<PerHolderPhaseHook>> =
        const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
fn emit_per_holder_phase(phase: PerHolderPhase) {
    PER_HOLDER_PHASE_HOOK.with(|h| {
        if let Some(f) = h.borrow_mut().as_mut() {
            f(phase);
        }
    });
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
            false,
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

    /// The clauses whose head is `n` value restrictions over `r`.
    fn value_clauses(d: &DlAx, it: &Interner, r: Role, n: usize) -> usize {
        d.clauses
            .iter()
            .filter(|(body, head)| {
                body.len() == 1
                    && head.len() == n
                    && head.iter().all(|&e| {
                        matches!(it.nodes[e as usize], Node::Exist(s, f) if s == r && nominal(it, f))
                    })
            })
            .count()
    }

    fn role_id(it: &Interner, name: &str) -> Role {
        it.role_id(&RoleName::Object(ObjectProperty::new(format!(
            "http://ex.org/{name}"
        ))))
        .unwrap()
    }

    /// Whether some class is told to be below `∃r.⊤`.
    fn told_some(ax: &Axioms, it: &Interner, r: Role) -> bool {
        ax.subs.iter().any(|&(_, e)| {
            let has = |e: Ex| it.nodes[e as usize] == Node::Exist(r, TOP);
            has(e) || matches!(it.nodes[e as usize], Node::Conj(a, b) if has(a) || has(b))
        })
    }

    #[test]
    fn a_functional_property_with_an_enumerated_range_distributes_over_its_values() {
        use ClassExpression as C;
        let thing = Box::new(C::Class(Class::thing()));
        let axioms = [
            AxiomKind::FunctionalObjectProperty(role("r")),
            AxiomKind::ObjectPropertyRange(role("r"), c("V")),
            AxiomKind::EquivalentClasses([c("V"), one_of(&["a", "b", "c"])].into()),
            AxiomKind::SubClassOf(c("D"), C::ObjectExactCardinality(1, role("r"), None)),
            AxiomKind::SubClassOf(c("E"), C::ObjectMinCardinality(1, role("r"), None)),
            AxiomKind::SubClassOf(c("F"), C::ObjectSomeValuesFrom(role("r"), thing)),
            AxiomKind::SubClassOf(
                c("G"),
                C::ObjectMaxCardinality(2, role("r"), Some(Box::new(c("H")))),
            ),
        ];
        let (t, d, ax, it) = run_rooted(&axioms).unwrap();
        assert!(t.iter().all(|&taken| taken));
        let r = role_id(&it, "r");
        // D, E and F each get the disjunction of the three value restrictions
        assert_eq!(value_clauses(&d, &it, r, 3), 3);
        assert!(!told_some(&ax, &it, r));
        // the functional property axiom alone bounds r, so the exact cardinality and
        // the maximum of two add no holder
        assert_eq!(d.atmost.len(), 1);
        let (t, d, ax, it) = with_value_cases(false, || run_rooted(&axioms)).unwrap();
        assert!(t.iter().all(|&taken| taken));
        let r = role_id(&it, "r");
        assert_eq!(value_clauses(&d, &it, r, 3), 0);
        assert!(told_some(&ax, &it, r));
        assert_eq!(d.atmost.len(), 3);
    }

    #[test]
    fn value_cases_need_a_taken_functional_property_and_a_small_named_enumeration() {
        use ClassExpression as C;
        let some = |r: &str| C::ObjectMinCardinality(1, role(r), None);
        let nine: Vec<String> = (0..=MAX_VALUE_CASES).map(|i| format!("w{i}")).collect();
        let nine: Vec<&str> = nine.iter().map(String::as_str).collect();
        let axioms = [
            union(),
            // p has the range and no functional property axiom
            AxiomKind::ObjectPropertyRange(role("p"), one_of(&["a", "b"])),
            AxiomKind::SubClassOf(c("D"), some("p")),
            // q is functional and its enumeration is too wide
            AxiomKind::FunctionalObjectProperty(role("q")),
            AxiomKind::ObjectPropertyRange(role("q"), one_of(&nine)),
            AxiomKind::SubClassOf(c("D"), some("q")),
            // s is functional and its range is no enumeration
            AxiomKind::FunctionalObjectProperty(role("s")),
            AxiomKind::ObjectPropertyRange(role("s"), c("W")),
            AxiomKind::SubClassOf(c("D"), some("s")),
            // t has two enumerated ranges, and the smaller one is used whole
            AxiomKind::FunctionalObjectProperty(role("t")),
            AxiomKind::ObjectPropertyRange(role("t"), one_of(&["a", "b", "c"])),
            AxiomKind::ObjectPropertyRange(role("t"), c("V")),
            AxiomKind::SubClassOf(c("V"), one_of(&["c", "d"])),
            AxiomKind::SubClassOf(c("D"), some("t")),
            // the inverse of u is functional, and only that direction is rewritten
            AxiomKind::InverseFunctionalObjectProperty(role("u")),
            AxiomKind::ObjectPropertyRange(role("u").inverse(), one_of(&["a", "b"])),
            AxiomKind::SubClassOf(c("D"), some("u")),
            AxiomKind::SubClassOf(
                c("D"),
                C::ObjectMinCardinality(1, role("u").inverse(), None),
            ),
            // a qualified restriction keeps its successor
            AxiomKind::SubClassOf(c("D"), C::ObjectSomeValuesFrom(role("t"), Box::new(c("X")))),
        ];
        let (t, d, _, it) = run_rooted(&axioms).unwrap();
        assert!(t.iter().all(|&taken| taken));
        let [p, q, s, t, u] = ["p", "q", "s", "t", "u"].map(|name| role_id(&it, name));
        for (r, n) in [(p, 2), (q, nine.len()), (s, 2), (u, 2)] {
            assert_eq!(value_clauses(&d, &it, r, n), 0, "role {r}");
            assert!(it.get(&Node::Exist(r, TOP)).is_some(), "role {r}");
        }
        assert_eq!(value_clauses(&d, &it, t, 2), 1);
        assert_eq!(value_clauses(&d, &it, t, 3), 0);
        assert!(it.get(&Node::Exist(t, TOP)).is_none());
        let inverse = it
            .role_id(&RoleName::Inverse(ObjectProperty::new("http://ex.org/u")))
            .unwrap();
        assert_eq!(value_clauses(&d, &it, inverse, 2), 1);
        let x = it.get(&Node::Class(
            it.classes.get(&Class::new("http://ex.org/X")).unwrap(),
        ));
        assert!(it.get(&Node::Exist(t, x.unwrap())).is_some());
    }

    #[test]
    fn value_cases_read_a_range_that_the_el_normalization_took() {
        let mut it = Interner::new();
        let mut ax = Axioms::default();
        let r = it.role(RoleName::Object(ObjectProperty::new("http://ex.org/r")));
        let v = it.class(&Class::new("http://ex.org/V"));
        ax.ranges.push((r, v));
        let axioms = [
            AxiomKind::FunctionalObjectProperty(role("r")),
            AxiomKind::EquivalentClasses([c("V"), one_of(&["a", "b"])].into()),
            AxiomKind::SubClassOf(
                c("D"),
                ClassExpression::ObjectMinCardinality(1, role("r"), None),
            ),
        ];
        let refs: Vec<&AxiomKind> = axioms.iter().collect();
        let allowed = Allowed {
            counting: true,
            rooted: true,
            order: false,
            ..Allowed::default()
        };
        let (taken, d) = normalize(&refs, &mut it, &mut ax, None, &|| false, allowed)
            .unwrap()
            .unwrap();
        assert!(taken.iter().all(|&t| t));
        assert_eq!(value_clauses(&d, &it, r, 2), 1);
    }

    /// The heap bytes that the tables of `v` take, by their capacities.
    fn value_ranges_heap(v: &ValueRanges) -> usize {
        use super::super::dl_clause::hash_table_bytes;
        let mut heap = hash_table_bytes(v.functional.capacity(), size_of::<Role>())
            + hash_table_bytes(v.values.capacity(), size_of::<(Role, Vec<Individual>)>());
        for is in v.values.values() {
            heap += is.capacity() * size_of::<Individual>();
            heap += is
                .iter()
                .map(super::super::dl_reduce::ind_retained_bytes)
                .sum::<usize>();
        }
        heap
    }

    #[test]
    fn value_ranges_admit_their_tables_and_answer_a_stop() {
        use super::super::horn::PairBudget;
        // the state after the pass over the role axioms, by hand
        let mut it = Interner::new();
        let ax = Axioms::default();
        let r = it.role(RoleName::Object(ObjectProperty::new("http://ex.org/r")));
        let m = it.fresh_class();
        let mut all = Out::default();
        all.atmost.push((m, 1, r, TOP));
        all.subs.push((TOP, m));
        let mut axioms = vec![
            AxiomKind::ObjectPropertyRange(role("r"), c("V")),
            AxiomKind::SubClassOf(c("V"), one_of(&["a", "b"])),
        ];
        // enough axioms for the scans to reach a poll
        axioms
            .extend((0..2 * NORM_POLL).map(|i| AxiomKind::SubClassOf(c(&format!("A{i}")), c("B"))));
        let refs: Vec<&AxiomKind> = axioms.iter().collect();
        let taken = vec![true; refs.len()];
        let build = |all: &Out, limit: Option<usize>, stop: &dyn Fn() -> bool| {
            let mut budget = PairBudget::new(limit, &ax);
            let mut work = 0;
            let mut v = ValueRanges::functional(&it, all, &mut budget, &mut work, stop)?;
            budget.set_fixed(v.bytes);
            v.read(&refs, &taken, None, &it, &ax, &mut budget, &mut work, stop)?;
            let heap = value_ranges_heap(&v);
            Ok::<_, Halt>((
                v.functional.len(),
                v.values.get(&r).map(Vec::len),
                v.bytes,
                heap,
            ))
        };
        let (functional, values, bytes, heap) = build(&all, None, &|| false).unwrap();
        assert_eq!((functional, values), (1, Some(2)));
        // a table's buckets are a power of two, which the entries asked for undercount
        assert!(bytes >= heap, "{bytes} {heap}");
        assert!(heap > 0);
        // the least limit that admits the interner and the axioms alone
        let admits = |limit: usize| PairBudget::new(Some(limit), &ax).check(&it, 0).is_ok();
        let least = |ok: &dyn Fn(usize) -> bool| {
            let mut high = 1usize;
            while !ok(high) {
                high *= 2;
            }
            let mut low = 0usize;
            while low + 1 < high {
                let mid = low + (high - low) / 2;
                if ok(mid) {
                    high = mid;
                } else {
                    low = mid;
                }
            }
            high
        };
        let base = least(&admits);
        let fits = least(&|limit| build(&all, Some(limit), &|| false).is_ok());
        assert!(fits >= base + bytes, "{fits} {base} {bytes}");
        assert!(fits >= base + heap, "{fits} {base} {heap}");
        assert!(matches!(
            build(&all, Some(fits - 1), &|| false),
            Err(Halt::Memory(_))
        ));
        assert_eq!(build(&all, None, &|| true), Err(Halt::Stopped));
        // a maximum that is no functional property axiom reads nothing
        let mut other = Out::default();
        other.atmost.push((m, 1, r, TOP));
        other.subs.push((m, TOP));
        assert_eq!(build(&other, None, &|| false), Ok((0, None, 0, 0)));
    }

    #[test]
    fn value_ranges_charge_the_buckets_of_many_functional_roles() {
        use super::super::horn::PairBudget;
        // each count leaves its table with more buckets than the entries fill
        for count in [1usize, 3, 5, 9, 17, 100] {
            let mut it = Interner::new();
            let ax = Axioms::default();
            let mut all = Out::default();
            let mut axioms = Vec::new();
            for i in 0..count {
                let name = format!("r{i}");
                let r = it.role(RoleName::Object(ObjectProperty::new(format!(
                    "http://ex.org/{name}"
                ))));
                let m = it.fresh_class();
                all.atmost.push((m, 1, r, TOP));
                all.subs.push((TOP, m));
                axioms.push(AxiomKind::ObjectPropertyRange(role(&name), c(&name)));
                axioms.push(AxiomKind::SubClassOf(c(&name), one_of(&["a", "b", "c"])));
            }
            let refs: Vec<&AxiomKind> = axioms.iter().collect();
            let taken = vec![true; refs.len()];
            let mut budget = PairBudget::new(None, &ax);
            let mut work = 0;
            let stop = || false;
            let mut v = ValueRanges::functional(&it, &all, &mut budget, &mut work, &stop).unwrap();
            assert_eq!(value_ranges_heap(&v), v.bytes, "{count} functional roles");
            v.read(&refs, &taken, None, &it, &ax, &mut budget, &mut work, &stop)
                .unwrap();
            assert_eq!((v.functional.len(), v.values.len()), (count, count));
            assert_eq!(value_ranges_heap(&v), v.bytes, "{count} roles with values");
        }
    }

    #[test]
    fn value_ranges_read_only_the_axioms_that_the_run_took() {
        use super::super::horn::PairBudget;
        let mut it = Interner::new();
        let ax = Axioms::default();
        let r = it.role(RoleName::Object(ObjectProperty::new("http://ex.org/r")));
        let m = it.fresh_class();
        let mut all = Out::default();
        all.atmost.push((m, 1, r, TOP));
        all.subs.push((TOP, m));
        let axioms = [
            AxiomKind::ObjectPropertyRange(role("r"), c("V")),
            AxiomKind::EquivalentClasses([c("V"), one_of(&["a", "b"])].into()),
            AxiomKind::SubClassOf(c("V"), one_of(&["a", "b", "c"])),
            // neither a range of a functional role nor an enumeration of such a range
            AxiomKind::ObjectPropertyRange(role("s"), c("W")),
            AxiomKind::SubClassOf(c("W"), one_of(&["a"])),
            AxiomKind::SubClassOf(c("V"), c("W")),
        ];
        let refs: Vec<&AxiomKind> = axioms.iter().collect();
        let read = |taken: [bool; 6], marks: Option<&mut [bool]>| {
            let mut budget = PairBudget::new(None, &ax);
            let mut work = 0;
            let stop = || false;
            let mut v = ValueRanges::functional(&it, &all, &mut budget, &mut work, &stop).unwrap();
            v.read(
                &refs,
                &taken,
                marks,
                &it,
                &ax,
                &mut budget,
                &mut work,
                &stop,
            )
            .unwrap();
            v.values.get(&r).map(Vec::len)
        };
        // the first read marks the axioms that a value case could read and fills nothing
        let mut marks = [false; 6];
        assert_eq!(read([false; 6], Some(&mut marks)), None);
        assert_eq!(marks, [true, true, true, false, false, false]);
        assert_eq!(read([true; 6], None), Some(2));
        // without the equivalence, the wider enumeration is the one that the run kept
        assert_eq!(read([true, false, true, true, true, true], None), Some(3));
        // no enumeration that the run kept, or no range
        assert_eq!(read([true, false, false, true, true, true], None), None);
        assert_eq!(read([false, true, true, true, true, true], None), None);
    }

    /// Item 1705, review of `3e2a34597`: the normalization leaves the equivalence out,
    /// since it holds a maximum that the run does not count, and reports it as excluded.
    /// Its enumeration then decides nothing, so `∃r.⊤` keeps its successor.
    #[test]
    fn an_excluded_enumeration_gives_no_value_cases() {
        use ClassExpression as C;
        let axioms = |most: u32| {
            [
                union(),
                AxiomKind::FunctionalObjectProperty(role("r")),
                AxiomKind::ObjectPropertyRange(role("r"), c("V")),
                AxiomKind::EquivalentClasses(
                    [
                        c("V"),
                        one_of(&["a", "b"]),
                        C::ObjectMaxCardinality(most, role("s"), None),
                    ]
                    .into(),
                ),
                AxiomKind::SubClassOf(c("D"), C::ObjectMinCardinality(1, role("r"), None)),
            ]
        };
        let equivalence = |axioms: &[AxiomKind]| {
            axioms
                .iter()
                .position(|k| matches!(k, AxiomKind::EquivalentClasses(_)))
                .unwrap()
        };
        let excluded = axioms(u32::MAX);
        let (t, d, _, it) = run_rooted(&excluded).unwrap();
        let at = equivalence(&excluded);
        assert!(!t[at], "the equivalence is left out");
        assert!(
            t.iter().enumerate().all(|(i, &taken)| taken || i == at),
            "{t:?}"
        );
        let r = role_id(&it, "r");
        assert_eq!(value_clauses(&d, &it, r, 2), 0);
        assert!(it.get(&Node::Exist(r, TOP)).is_some());
        // the same axioms with a maximum that the run counts
        let kept = axioms(3);
        let (t, d, _, it) = run_rooted(&kept).unwrap();
        assert!(t.iter().all(|&taken| taken));
        let r = role_id(&it, "r");
        assert_eq!(value_clauses(&d, &it, r, 2), 1);
        assert!(it.get(&Node::Exist(r, TOP)).is_none());
    }

    #[test]
    fn value_cases_admit_each_nominal_before_interning_it() {
        use super::super::horn::PairBudget;
        let mut values = ValueRanges::default();
        let run = |values: &ValueRanges, r: Role, it: &mut Interner, headroom: Option<usize>| {
            let ax = Axioms::default();
            let limit = headroom.map(|h| it.core_bytes() + ax.bytes() + h);
            let mut budget = PairBudget::new(limit, &ax);
            let mut work = 0usize;
            let mut n = Norm {
                it,
                out: Out::default(),
                counting: true,
                rooted: true,
                diagonals_allowed: false,
                per_holder: false,
                order: false,
                data: false,
                card_atoms: None,
                values: Some(values),
                split_named_one_of: false,
                role_schema: false,
                budget: Some(&mut budget),
                scratch_bytes: 0,
                stop: &|| false,
                work: &mut work,
                halt: None,
            };
            let made = n.value_cases(r);
            (made.is_ok(), n.halt)
        };
        let mut it = Interner::new();
        let r = it.role(RoleName::Object(ObjectProperty::new("http://ex.org/r")));
        values.functional.insert(r);
        values.values.insert(r, vec![ind("a"), ind("b")]);
        it.reserve_nodes(64);
        // room for the scratch vector and not for the first individual's tables
        let first = it.individual_growth(&ind("a")).unwrap();
        assert!(first > 64, "{first}");
        let (ok, halt) = run(&values, r, &mut it, Some(64));
        assert!(!ok);
        assert!(matches!(halt, Some(Halt::Memory(_))), "{halt:?}");
        assert!(
            it.individuals.is_empty(),
            "a refused nominal is not interned"
        );
        let (ok, halt) = run(&values, r, &mut it, None);
        assert!(ok && halt.is_none());
        assert_eq!(it.individuals.len(), 2);
    }

    #[test]
    fn the_growth_of_an_individual_bounds_what_its_nominal_adds() {
        let mut it = Interner::new();
        for i in 0..300 {
            let named = ind(&format!("i{i}"));
            let growth = it.individual_growth(&named).unwrap();
            let before = it.core_bytes();
            it.individual(&named);
            let added = it.core_bytes() - before;
            assert!(growth >= added && growth > 0, "{i}: {growth} {added}");
            assert_eq!(it.individual_growth(&named), Some(0));
        }
        let anonymous = Individual::Anonymous(crate::model::AnonymousIndividual::new("b0"));
        let growth = it.individual_growth(&anonymous).unwrap();
        let before = it.core_bytes();
        it.individual(&anonymous);
        assert!(growth >= it.core_bytes() - before && growth > 0);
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
                0,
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
            let res =
                DiagonalRules::add(&mut it, &mut ax, &out, &seen, &inv, true, cap, 0, &|| false);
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
        assert_eq!(dl.rdis[0].len(), 1);
        assert!(dl.rdis[0][0].1);

        let mut mix_vec = vec![p; 500];
        mix_vec.push(q);
        let mix = AxiomKind::DisjointObjectProperties(mix_vec.into());
        let mut it = Interner::new();
        let mut ax = Axioms::default();
        let (taken, dl) = normalize(&[&disj, &mix], &mut it, &mut ax, None, &|| false, allowed)
            .unwrap()
            .unwrap();
        assert_eq!(taken, vec![true, true]);
        assert_eq!(dl.rdis.len(), 1);
        assert_eq!(dl.rdis[0].len(), 2);
        assert_eq!(dl.rdis[0].iter().filter(|&&(_, rep)| rep).count(), 1);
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

        // 1. Stale pre-interning baseline gap in Tier D role pass (linear group storage).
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
        let group_bytes = 400usize * std::mem::size_of::<(Role, bool)>();
        let tight_limit = pre_baseline + group_bytes + 1024;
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
            "expected Halt::Memory in dl_norm when post-interning + group exceed limit, got {:?}",
            err.err()
        );

        let mut it_ok = Interner::new();
        let mut ax_ok = Axioms::default();
        let (taken, dl) = normalize(
            &[&disj, &disjoint_400],
            &mut it_ok,
            &mut ax_ok,
            Some(pre_baseline + group_bytes + 512 * 1024),
            &|| false,
            allowed,
        )
        .unwrap()
        .unwrap();
        assert_eq!(taken, vec![true, true]);
        assert_eq!(dl.rdis.len(), 1);
        assert_eq!(dl.rdis[0].len(), 400);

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
        let group_bytes = 400usize * std::mem::size_of::<(Role, bool)>();

        // 1. Tight limit below post-interning + group storage fails cleanly.
        let growth_limit = pre_baseline + group_bytes;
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

        // 2. With linear headroom (well below the old quadratic pair table), all three groups fit.
        let mut it_ok = Interner::new();
        let mut ax_ok = Axioms::default();
        let (taken, dl) = normalize(
            &[&disj, &disjoint_400, &dup_first, &disjoint_200],
            &mut it_ok,
            &mut ax_ok,
            Some(pre_baseline + 512 * 1024),
            &|| false,
            allowed,
        )
        .unwrap()
        .unwrap();
        assert_eq!(taken, vec![true, true, true, true]);
        assert_eq!(dl.rdis.len(), 3);
        assert_eq!(dl.rdis[0].len(), 400);
        assert_eq!(dl.rdis[1].len(), 1);
        assert!(dl.rdis[1][0].1);
        assert_eq!(dl.rdis[2].len(), 200);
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
    fn guarded_minima_keep_the_strongest_per_role_and_filler_after_validation() {
        let (d, _, mut it) = run_order(
            "SubClassOf(ObjectIntersectionOf(:A ObjectMinCardinality(2 :r :B)
             ObjectMinCardinality(5 :r :B) ObjectMinCardinality(3 :s :B)
             ObjectMinCardinality(4 :r :C)) :Goal)",
            true,
        );
        let r = it.role(RoleName::Object(ObjectProperty::new("http://ex.org/r")));
        let b = it.class(&Class::new("http://ex.org/B"));
        assert_eq!(d.lazy.len(), 3);
        assert_eq!(
            d.lazy
                .iter()
                .filter(|t| t.2 == r && t.3 == b)
                .map(|t| t.1)
                .collect::<Vec<_>>(),
            [4]
        );
        let (d, _, _) = run_order(
            "SubClassOf(ObjectIntersectionOf(:A ObjectExactCardinality(2 :r :B)
             ObjectMinCardinality(4 :r :B)) :Goal)",
            true,
        );
        assert_eq!(d.lazy.len(), 1);
        assert_eq!(d.lazy[0].1, 3);
        assert_eq!(d.lazy[0].4.len(), 2, "the exact upper alternative survives");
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

    #[test]
    fn per_holder_retry_polls_stop_at_entry_and_during_class_axiom_walk() {
        use std::cell::Cell;
        use std::rc::Rc;

        let r = self::role("r");
        let mut owned = vec![
            union(),
            AxiomKind::SubClassOf(c("A"), ClassExpression::ObjectHasSelf(r.clone())),
            AxiomKind::SubClassOf(
                c("A"),
                ClassExpression::ObjectMaxCardinality(2, r.clone(), None),
            ),
        ];
        for i in 0..40 {
            owned.push(AxiomKind::SubClassOf(
                c(&format!("M{i}")),
                ClassExpression::ObjectMinCardinality(
                    MAX_MIN,
                    r.clone(),
                    Some(Box::new(c(&format!("F{i}")))),
                ),
            ));
        }
        let axioms: Vec<&AxiomKind> = owned.iter().collect();
        let allowed = Allowed {
            counting: true,
            order: false,
            ..Allowed::default()
        };

        struct ClearHook;
        impl Drop for ClearHook {
            fn drop(&mut self) {
                PER_HOLDER_PHASE_HOOK.with(|h| *h.borrow_mut() = None);
            }
        }
        let _guard = ClearHook;

        // 1. Cancellation armed at retry entry must stop before normalizing any class axiom
        // in the second pass.
        let stop_flag = Rc::new(Cell::new(false));
        let visited = Rc::new(Cell::new(0usize));
        {
            let stop_flag = Rc::clone(&stop_flag);
            let visited = Rc::clone(&visited);
            PER_HOLDER_PHASE_HOOK.with(|h| {
                *h.borrow_mut() = Some(Box::new(move |phase| match phase {
                    PerHolderPhase::RetryEntry { .. } => stop_flag.set(true),
                    PerHolderPhase::ClassAxiom(n) => visited.set(n),
                    _ => {}
                }));
            });
        }
        let mut it = Interner::new();
        let mut ax = Axioms::default();
        let stop_cb = {
            let stop_flag = Rc::clone(&stop_flag);
            move || stop_flag.get()
        };
        let err = normalize(&axioms, &mut it, &mut ax, None, &stop_cb, allowed);
        assert!(
            matches!(err, Err(Halt::Stopped)),
            "expected Halt::Stopped at per-holder retry entry, got {:?}",
            err.err()
        );
        assert_eq!(
            visited.get(),
            0,
            "second pass must not normalize class axioms after stop is armed at retry entry"
        );

        // 2. Cancellation armed during the second pass's class-axiom walk must stop within
        // a bounded number of witness axioms instead of finishing all 43 class axioms.
        stop_flag.set(false);
        visited.set(0);
        {
            let stop_flag = Rc::clone(&stop_flag);
            let visited = Rc::clone(&visited);
            PER_HOLDER_PHASE_HOOK.with(|h| {
                *h.borrow_mut() = Some(Box::new(move |phase| {
                    if let PerHolderPhase::ClassAxiom(n) = phase {
                        visited.set(n);
                        if n >= 5 {
                            stop_flag.set(true);
                        }
                    }
                }));
            });
        }
        let mut it2 = Interner::new();
        let mut ax2 = Axioms::default();
        let stop_cb2 = {
            let stop_flag = Rc::clone(&stop_flag);
            move || stop_flag.get()
        };
        let err2 = normalize(&axioms, &mut it2, &mut ax2, None, &stop_cb2, allowed);
        assert!(
            matches!(err2, Err(Halt::Stopped)),
            "expected Halt::Stopped during second-pass class-axiom walk, got {:?}",
            err2.err()
        );
        assert!(
            visited.get() < 15,
            "expected early stop during second-pass witness walk, visited {} class axioms",
            visited.get()
        );
    }

    #[test]
    fn per_holder_witness_family_growth_respects_tight_memory_budget() {
        let r = self::role("r");
        let mut owned = vec![
            union(),
            AxiomKind::SubClassOf(c("A"), ClassExpression::ObjectHasSelf(r.clone())),
            AxiomKind::SubClassOf(
                c("A"),
                ClassExpression::ObjectMaxCardinality(2, r.clone(), None),
            ),
        ];
        for i in 0..40 {
            owned.push(AxiomKind::SubClassOf(
                c(&format!("M{i}")),
                ClassExpression::ObjectMinCardinality(
                    MAX_MIN,
                    r.clone(),
                    Some(Box::new(c(&format!("F{i}")))),
                ),
            ));
        }
        let axioms: Vec<&AxiomKind> = owned.iter().collect();
        let allowed = Allowed {
            counting: true,
            order: false,
            ..Allowed::default()
        };

        // Direct per-holder pass with a tight cap above the pre-witness baseline must refuse
        // before interning the 40 witness families (40 * 192 = 7,680 nodes).
        let mut it = Interner::new();
        let mut ax = Axioms::default();
        for i in 0..40 {
            it.class(&Class::new(format!("http://ex.org/M{i}")));
            it.class(&Class::new(format!("http://ex.org/F{i}")));
        }
        it.shrink_nodes();
        let nodes_before = it.len();
        let base_bytes = it.core_bytes() + ax.bytes();
        let tight_cap = base_bytes + 4096;
        let err = normalize_within(
            &axioms,
            &mut it,
            &mut ax,
            Some(tight_cap),
            &|| false,
            allowed,
            ORDER_RELATIONS,
            true,
            true,
        );
        assert!(
            matches!(err, Err(Halt::Memory(used)) if used > tight_cap),
            "expected Halt::Memory under tight cap {tight_cap}, got {:?}",
            err.err()
        );
        assert!(
            it.len() < nodes_before + 128,
            "interner grew from {nodes_before} to {} nodes before refusing witness-family growth",
            it.len()
        );

        // Full `normalize` under a tight cap must likewise refuse inside the class-axiom
        // witness walk instead of interning all 40 witness families before `active_self_roles`.
        let mut it2 = Interner::new();
        let mut ax2 = Axioms::default();
        let base2 = it2.core_bytes() + ax2.bytes();
        let tight_cap2 = base2 + 32 * 1024;
        let err2 = normalize(
            &axioms,
            &mut it2,
            &mut ax2,
            Some(tight_cap2),
            &|| false,
            allowed,
        );
        assert!(
            matches!(err2, Err(Halt::Memory(used)) if used > tight_cap2),
            "expected Halt::Memory in full normalize under tight cap {tight_cap2}, got {:?}",
            err2.err()
        );
        assert!(
            it2.len() < 1000,
            "full normalize interned {} nodes before refusing witness-family growth",
            it2.len()
        );

        // Full `normalize` where Pass 1 finishes right below an interner capacity doubling
        // boundary and Pass 2 (`per_holder = true`) refuses before doubling `it.nodes` for
        // the new holder classes.
        use std::cell::Cell;
        use std::rc::Rc;
        struct ClearHook;
        impl Drop for ClearHook {
            fn drop(&mut self) {
                PER_HOLDER_PHASE_HOOK.with(|h| *h.borrow_mut() = None);
            }
        }
        let _guard = ClearHook;

        // First measure how many nodes Pass 1 produces before re-entering Pass 2, then
        // pad `it3` so Pass 1 ends just below a power-of-two node capacity and Pass 2's
        // new holder classes cross that boundary.
        let mut probe_it = Interner::new();
        let mut probe_ax = Axioms::default();
        let retry_nodes = Rc::new(Cell::new(0usize));
        let retry_core = Rc::new(Cell::new(0usize));
        let visited_pass2 = Rc::new(Cell::new(0usize));
        {
            let retry_nodes = Rc::clone(&retry_nodes);
            let retry_core = Rc::clone(&retry_core);
            let visited = Rc::clone(&visited_pass2);
            PER_HOLDER_PHASE_HOOK.with(|h| {
                *h.borrow_mut() = Some(Box::new(move |phase| match phase {
                    PerHolderPhase::RetryEntry {
                        nodes_len,
                        core_bytes,
                    } => {
                        retry_nodes.set(nodes_len);
                        retry_core.set(core_bytes);
                    }
                    PerHolderPhase::ClassAxiom(n) => visited.set(n),
                    _ => {}
                }));
            });
        }
        let _ = normalize(
            &axioms,
            &mut probe_it,
            &mut probe_ax,
            None,
            &|| false,
            allowed,
        );
        let pass1_total_nodes = retry_nodes.get();
        assert!(pass1_total_nodes > 0, "expected Pass 2 retry to trigger");
        let target_cap = pass1_total_nodes.next_power_of_two();
        let pad_count = target_cap.saturating_sub(pass1_total_nodes + 5);

        let mut it3_probe = Interner::new();
        let mut ax3_probe = Axioms::default();
        for i in 0..pad_count {
            it3_probe.class(&Class::new(format!("http://ex.org/Pad{i}")));
        }
        it3_probe.reserve_nodes(target_cap - it3_probe.len());
        retry_nodes.set(0);
        retry_core.set(0);
        let _ = normalize(
            &axioms,
            &mut it3_probe,
            &mut ax3_probe,
            None,
            &|| false,
            allowed,
        );
        let pass1_core = retry_core.get();
        assert_eq!(retry_nodes.get(), target_cap - 5);

        // Allowing `pass1_core + 128 KiB` lets Pass 1 finish cleanly (its `all` + `RoleBox`
        // stay well under 128 KiB) while refusing Pass 2 before `it3.nodes` doubles from
        // `target_cap` to `2 * target_cap` (`target_cap * NODE_BYTES` >= 320 KiB).
        let mut it3 = Interner::new();
        let mut ax3 = Axioms::default();
        for i in 0..pad_count {
            it3.class(&Class::new(format!("http://ex.org/Pad{i}")));
        }
        it3.reserve_nodes(target_cap - it3.len());
        let cap3 = pass1_core + 128 * 1024;
        retry_nodes.set(0);
        visited_pass2.set(0);
        let err3 = normalize(&axioms, &mut it3, &mut ax3, Some(cap3), &|| false, allowed);
        assert!(
            retry_nodes.get() > 0,
            "Pass 1 must finish and enter Pass 2 under cap {cap3}; err={:?}",
            err3.err()
        );
        assert!(
            matches!(err3, Err(Halt::Memory(used)) if used > cap3),
            "expected Halt::Memory during Pass 2 before interner doubling, got {:?}",
            err3.err()
        );
        assert_eq!(
            it3.nodes.capacity(),
            target_cap,
            "Pass 2 must refuse before doubling it.nodes past {target_cap}"
        );
        assert!(
            visited_pass2.get() < 20,
            "Pass 2 must refuse early when crossing capacity boundary, visited {} axioms",
            visited_pass2.get()
        );
    }

    #[test]
    fn per_holder_retry_polls_stop_during_preliminary_scan_and_skipped_prefixes() {
        use std::cell::Cell;
        use std::rc::Rc;

        struct ClearHook;
        impl Drop for ClearHook {
            fn drop(&mut self) {
                PER_HOLDER_PHASE_HOOK.with(|h| *h.borrow_mut() = None);
            }
        }
        let _guard = ClearHook;

        let r = self::role("r");
        let allowed = Allowed {
            counting: true,
            order: false,
            ..Allowed::default()
        };

        // 1. Arming stop immediately after Pass 2's re-entry poll must halt inside the
        // preliminary counting probe before scanning a long prefix of non-counting
        // disjunctive axioms leading up to a late counting axiom.
        let mut owned = Vec::new();
        for i in 0..600 {
            owned.push(AxiomKind::SubClassOf(
                c(&format!("D{i}")),
                ClassExpression::ObjectUnionOf([c(&format!("P{i}")), c(&format!("Q{i}"))].into()),
            ));
        }
        owned.push(AxiomKind::SubClassOf(
            c("A"),
            ClassExpression::ObjectHasSelf(r.clone()),
        ));
        owned.push(AxiomKind::SubClassOf(
            c("A"),
            ClassExpression::ObjectMaxCardinality(2, r.clone(), None),
        ));
        owned.push(AxiomKind::SubClassOf(
            c("M"),
            ClassExpression::ObjectMinCardinality(2, r.clone(), Some(Box::new(c("F")))),
        ));
        let axioms: Vec<&AxiomKind> = owned.iter().collect();

        let stop_flag = Rc::new(Cell::new(false));
        let probe_visited = Rc::new(Cell::new(0usize));
        {
            let stop_flag = Rc::clone(&stop_flag);
            let probe_visited = Rc::clone(&probe_visited);
            PER_HOLDER_PHASE_HOOK.with(|h| {
                *h.borrow_mut() = Some(Box::new(move |phase| match phase {
                    PerHolderPhase::AfterEntryPoll => stop_flag.set(true),
                    PerHolderPhase::CountingProbe(n) => probe_visited.set(n),
                    _ => {}
                }));
            });
        }
        let mut it = Interner::new();
        let mut ax = Axioms::default();
        let stop_cb = {
            let stop_flag = Rc::clone(&stop_flag);
            move || stop_flag.get()
        };
        let err = normalize(&axioms, &mut it, &mut ax, None, &stop_cb, allowed);
        assert!(
            matches!(err, Err(Halt::Stopped)),
            "expected Halt::Stopped during preliminary counting probe, got {:?}",
            err.err()
        );
        assert!(
            probe_visited.get() > 0 && probe_visited.get() < 300,
            "expected stop before counting probe finished 600 non-counting axioms, visited {}",
            probe_visited.get()
        );

        // 2. Arming stop at the start of Pass 2's role pass must halt while skipping a
        // long prefix of non-role axioms before entering the class pass.
        stop_flag.set(false);
        let reached_class_pass = Rc::new(Cell::new(false));
        {
            let stop_flag = Rc::clone(&stop_flag);
            let reached_class_pass = Rc::clone(&reached_class_pass);
            PER_HOLDER_PHASE_HOOK.with(|h| {
                *h.borrow_mut() = Some(Box::new(move |phase| match phase {
                    PerHolderPhase::RolePassEntry => stop_flag.set(true),
                    PerHolderPhase::ClassPassEntry => reached_class_pass.set(true),
                    _ => {}
                }));
            });
        }
        let mut it2 = Interner::new();
        let mut ax2 = Axioms::default();
        let stop_cb2 = {
            let stop_flag = Rc::clone(&stop_flag);
            move || stop_flag.get()
        };
        let err2 = normalize(&axioms, &mut it2, &mut ax2, None, &stop_cb2, allowed);
        assert!(
            matches!(err2, Err(Halt::Stopped)),
            "expected Halt::Stopped while skipping non-role prefix, got {:?}",
            err2.err()
        );
        assert!(
            !reached_class_pass.get(),
            "role pass must stop while skipping 600 non-role axioms before entering class pass"
        );

        // 3. Arming stop at the start of Pass 2's class pass must halt while skipping a
        // long prefix of role axioms before normalizing the first class axiom.
        let mut owned3 = Vec::new();
        for i in 0..600 {
            owned3.push(AxiomKind::SubObjectPropertyOf(
                SubObjectPropertyExpression::Expression(self::role(&format!("rp{i}"))),
                self::role(&format!("rs{i}")),
            ));
        }
        owned3.push(union());
        owned3.push(AxiomKind::SubClassOf(
            c("A"),
            ClassExpression::ObjectHasSelf(r.clone()),
        ));
        owned3.push(AxiomKind::SubClassOf(
            c("A"),
            ClassExpression::ObjectMaxCardinality(2, r.clone(), None),
        ));
        owned3.push(AxiomKind::SubClassOf(
            c("M"),
            ClassExpression::ObjectMinCardinality(2, r.clone(), Some(Box::new(c("F")))),
        ));
        let axioms3: Vec<&AxiomKind> = owned3.iter().collect();

        stop_flag.set(false);
        let class_visited = Rc::new(Cell::new(0usize));
        {
            let stop_flag = Rc::clone(&stop_flag);
            let class_visited = Rc::clone(&class_visited);
            PER_HOLDER_PHASE_HOOK.with(|h| {
                *h.borrow_mut() = Some(Box::new(move |phase| match phase {
                    PerHolderPhase::ClassPassEntry => stop_flag.set(true),
                    PerHolderPhase::ClassAxiom(n) => class_visited.set(n),
                    _ => {}
                }));
            });
        }
        let mut it3 = Interner::new();
        let mut ax3 = Axioms::default();
        let stop_cb3 = {
            let stop_flag = Rc::clone(&stop_flag);
            move || stop_flag.get()
        };
        let err3 = normalize(&axioms3, &mut it3, &mut ax3, None, &stop_cb3, allowed);
        assert!(
            matches!(err3, Err(Halt::Stopped)),
            "expected Halt::Stopped while skipping role-axiom prefix in class pass, got {:?}",
            err3.err()
        );
        assert_eq!(
            class_visited.get(),
            0,
            "class pass must stop while skipping 600 role axioms before normalizing any class axiom"
        );
    }

    #[test]
    fn per_holder_witness_admission_charges_enclosing_body_and_taken_flags() {
        let r = self::role("r");
        let allowed = Allowed {
            counting: true,
            order: false,
            ..Allowed::default()
        };
        let width = 4000usize;
        let lhs_classes: Vec<ClassExpression> = (0..width).map(|i| c(&format!("B{i}"))).collect();

        let make_base = |axioms: &[&AxiomKind]| -> (Interner, Axioms, usize, usize) {
            let mut it = Interner::new();
            let ax = Axioms::default();
            for i in 0..width {
                it.class(&Class::new(format!("http://ex.org/B{i}")));
            }
            for name in ["A", "B", "C", "F"] {
                it.class(&Class::new(format!("http://ex.org/{name}")));
            }
            let r_prop = ObjectProperty::new("http://ex.org/r");
            it.role(RoleName::Object(r_prop.clone()));
            it.role(RoleName::Inverse(r_prop));
            for k in axioms {
                it.scope_axiom(k);
            }
            it.reserve_nodes(512);
            let nodes_before = it.len();
            let base_bytes = it.core_bytes() + ax.bytes();
            (it, ax, nodes_before, base_bytes)
        };

        let base_axioms = vec![
            union(),
            AxiomKind::SubClassOf(c("A"), ClassExpression::ObjectHasSelf(r.clone())),
            AxiomKind::SubClassOf(
                c("A"),
                ClassExpression::ObjectMaxCardinality(2, r.clone(), None),
            ),
        ];
        let witness_rhs =
            ClassExpression::ObjectMinCardinality(MAX_MIN, r.clone(), Some(Box::new(c("F"))));

        // 1. Isolated witness axiom fits comfortably under `base + 14 KiB` (and thus
        // `base + 17 KiB`), and the 4000-conjunct `body` buffer (16,000 bytes) also fits
        // by itself under `base + 17 KiB`. When combined on the same axiom, live `body` +
        // witness allocation exceed `base + 17 KiB` and must be refused before interning
        // the witness family.
        let mut iso_owned = base_axioms.clone();
        iso_owned.push(AxiomKind::SubClassOf(c("B0"), witness_rhs.clone()));
        let iso_refs: Vec<&AxiomKind> = iso_owned.iter().collect();

        let (mut it_iso, mut ax_iso, _, base_iso) = make_base(&iso_refs);
        let iso_res = normalize_within(
            &iso_refs,
            &mut it_iso,
            &mut ax_iso,
            Some(base_iso + 14 * 1024),
            &|| false,
            allowed,
            ORDER_RELATIONS,
            true,
            true,
        );
        assert!(
            iso_res.as_ref().is_ok_and(|o| o.is_some()),
            "isolated witness axiom must fit within base + 14 KiB, got {:?}",
            iso_res.err()
        );

        let mut wide_owned = base_axioms.clone();
        wide_owned.push(AxiomKind::SubClassOf(
            ClassExpression::ObjectIntersectionOf(lhs_classes.into_iter().collect()),
            witness_rhs.clone(),
        ));
        let wide_refs: Vec<&AxiomKind> = wide_owned.iter().collect();
        let (mut it_wide, mut ax_wide, nodes_wide_before, base_wide) = make_base(&wide_refs);
        let wide_cap = base_wide + 17 * 1024;
        let wide_res = normalize_within(
            &wide_refs,
            &mut it_wide,
            &mut ax_wide,
            Some(wide_cap),
            &|| false,
            allowed,
            ORDER_RELATIONS,
            true,
            true,
        );
        assert!(
            matches!(wide_res, Err(Halt::Memory(used)) if used > wide_cap),
            "wide-LHS witness axiom must be refused when live body + witness exceed cap {wide_cap}, got {:?}",
            wide_res.err()
        );
        assert!(
            it_wide.len() < nodes_wide_before + 16,
            "wide-LHS witness refused only after interning {} extra nodes",
            it_wide.len().saturating_sub(nodes_wide_before)
        );

        // 2. Pass-wide `taken` flags must be admitted before allocation and stay charged
        // for the lifetime of the pass: 16,384 skipped declarations add 16 KiB to `taken`
        // without adding any nodes or `all` entries.
        let mut padded_owned = iso_owned.clone();
        let decl = AxiomKind::Declaration(Entity::Class(Class::new("http://ex.org/B0")));
        for _ in 0..16_384 {
            padded_owned.push(decl.clone());
        }
        let padded_refs: Vec<&AxiomKind> = padded_owned.iter().collect();

        // 2a. `taken` alone (16,388 bytes) exceeds `base + 14 KiB` -> refuse before pass work.
        let (mut it_t1, mut ax_t1, nodes_t1_before, base_t1) = make_base(&padded_refs);
        let cap_t1 = base_t1 + 14 * 1024;
        let err_t1 = normalize_within(
            &padded_refs,
            &mut it_t1,
            &mut ax_t1,
            Some(cap_t1),
            &|| false,
            allowed,
            ORDER_RELATIONS,
            true,
            true,
        );
        assert!(
            matches!(err_t1, Err(Halt::Memory(used)) if used > cap_t1),
            "expected Halt::Memory when taken flags alone exceed cap {cap_t1}, got {:?}",
            err_t1.err()
        );
        assert_eq!(
            it_t1.len(),
            nodes_t1_before,
            "refusing oversized taken flags must intern zero nodes"
        );

        // 2b. `taken` (16,388 bytes) fits at entry and the witness fits in isolation under
        // `base + 18 KiB`, while their combination exceeds the cap -> refuse before
        // interning the witness family.
        let (mut it_iso18, mut ax_iso18, _, base_iso18) = make_base(&iso_refs);
        let iso18_res = normalize_within(
            &iso_refs,
            &mut it_iso18,
            &mut ax_iso18,
            Some(base_iso18 + 18 * 1024),
            &|| false,
            allowed,
            ORDER_RELATIONS,
            true,
            true,
        );
        assert!(
            iso18_res.as_ref().is_ok_and(|o| o.is_some()),
            "isolated witness must fit within base + 18 KiB, got {:?}",
            iso18_res.err()
        );

        let (mut it_t2, mut ax_t2, nodes_t2_before, base_t2) = make_base(&padded_refs);
        let cap_t2 = base_t2 + 18 * 1024;
        let err_t2 = normalize_within(
            &padded_refs,
            &mut it_t2,
            &mut ax_t2,
            Some(cap_t2),
            &|| false,
            allowed,
            ORDER_RELATIONS,
            true,
            true,
        );
        assert!(
            matches!(err_t2, Err(Halt::Memory(used)) if used > cap_t2),
            "expected Halt::Memory when taken + witness exceed cap {cap_t2}, got {:?}",
            err_t2.err()
        );
        assert!(
            it_t2.len() < nodes_t2_before + 16,
            "taken + witness refused only after interning {} extra nodes",
            it_t2.len().saturating_sub(nodes_t2_before)
        );
    }

    #[test]
    fn out_bytes_fast_matches_full_scan_across_mutations() {
        let mut a = Out::default();
        assert_eq!(a.bytes_fast(), a.bytes());

        a.subs.push((1, 2));
        a.push_disjoint(vec![3, 4, 5]);
        a.push_chain(vec![0, 1], 2);
        a.push_clause(vec![6, 7], vec![8, 9, 10]);
        a.push_ne(11, vec![12, 13, 14, 15]);
        a.push_lazy((Some(16), 2, 0, 17, vec![18, 19]));
        a.atmost.push((20, 1, 0, TOP));
        a.push_rdis(role_disjoint_pair(0, 1));
        a.irreflexive.push(0);
        a.reflexive.push(1);
        a.least.push((22, 23, 2, 0, TOP));
        a.functional.push(2);
        assert_eq!(a.bytes_fast(), a.bytes());

        let mark = a.mark();
        a.push_disjoint(vec![30, 31]);
        a.push_ne(32, vec![33, 34]);
        a.push_clause(vec![35], vec![36, 37]);
        assert_eq!(a.bytes_fast(), a.bytes());

        a.truncate(mark);
        assert_eq!(a.bytes_fast(), a.bytes());

        let mut b = Out::default();
        for i in 0..32u32 {
            b.push_ne(100 + i, vec![200 + i, 300 + i, 400 + i]);
            b.push_lazy((None, 1, 0, TOP, vec![500 + i]));
            b.push_rdis(role_disjoint_pair(i, i + 1));
        }
        assert_eq!(b.bytes_fast(), b.bytes());

        a.extend(b);
        assert_eq!(a.bytes_fast(), a.bytes());
    }

    #[test]
    fn bounded_entry_baseline_scan_polls_stop() {
        use std::cell::Cell;
        use std::rc::Rc;

        struct ClearHook;
        impl Drop for ClearHook {
            fn drop(&mut self) {
                PER_HOLDER_PHASE_HOOK.with(|h| *h.borrow_mut() = None);
            }
        }
        let _guard = ClearHook;

        let r = self::role("r");
        let base_owned = [
            union(),
            AxiomKind::SubClassOf(c("A"), ClassExpression::ObjectHasSelf(r.clone())),
            AxiomKind::SubClassOf(
                c("A"),
                ClassExpression::ObjectMaxCardinality(2, r.clone(), None),
            ),
            AxiomKind::SubClassOf(
                c("M"),
                ClassExpression::ObjectMinCardinality(2, r.clone(), Some(Box::new(c("F")))),
            ),
        ];
        let base_axioms: Vec<&AxiomKind> = base_owned.iter().collect();

        // Build an `Axioms` baseline with > NORM_POLL disjoint entries so `init_baseline_poll`
        // must poll `stop` during the baseline scan.
        let make_state = || {
            let mut it = Interner::new();
            let mut ax = Axioms::default();
            let ca = it.class(&Class::new("http://ex.org/A"));
            let cb = it.class(&Class::new("http://ex.org/B"));
            for _ in 0..600 {
                ax.disjoint.push(vec![ca, cb]);
            }
            (it, ax)
        };
        let allowed = Allowed {
            counting: true,
            order: false,
            ..Allowed::default()
        };

        // 1. Direct `PairBudget::init_baseline_poll` cancellation check.
        let (it_direct, ax_direct) = make_state();
        let mut direct_budget = super::super::horn::PairBudget::new(Some(usize::MAX), &ax_direct);
        let mut direct_work = 0usize;
        let direct_calls = Cell::new(0usize);
        let direct_stop = || {
            let n = direct_calls.get() + 1;
            direct_calls.set(n);
            true
        };
        let direct_res = direct_budget.init_baseline_poll(&it_direct, &mut |n| {
            poll_work(&mut direct_work, n, &direct_stop)
        });
        assert!(
            matches!(direct_res, Err(Halt::Stopped)),
            "expected Halt::Stopped directly from PairBudget::init_baseline_poll, got {:?}",
            direct_res.err()
        );
        assert_eq!(direct_calls.get(), 1);

        // 2. Generous cap (`Some(usize::MAX)`) ensures `PairBudget::check` cannot fail with
        // `Halt::Memory`, so `Halt::Stopped` on the 2nd callback can come ONLY from the
        // polled baseline scan before `AfterBaselineInit`.
        let reached_after_baseline = Rc::new(Cell::new(false));
        {
            let reached = Rc::clone(&reached_after_baseline);
            PER_HOLDER_PHASE_HOOK.with(|h| {
                *h.borrow_mut() = Some(Box::new(move |phase| {
                    if phase == PerHolderPhase::AfterBaselineInit {
                        reached.set(true);
                    }
                }));
            });
        }
        let (mut it_hi, mut ax_hi) = make_state();
        let calls_hi = Cell::new(0usize);
        let stop_hi = || {
            let n = calls_hi.get() + 1;
            calls_hi.set(n);
            n >= 2
        };
        let res_hi = normalize_within(
            &base_axioms,
            &mut it_hi,
            &mut ax_hi,
            Some(usize::MAX),
            &stop_hi,
            allowed,
            ORDER_RELATIONS,
            true,
            true,
        );
        assert!(
            matches!(res_hi, Err(Halt::Stopped)),
            "expected Halt::Stopped during bounded baseline scan under generous cap, got {:?}",
            res_hi.err()
        );
        assert_eq!(
            calls_hi.get(),
            2,
            "expected entry poll plus one baseline scan poll, got {}",
            calls_hi.get()
        );
        assert!(
            !reached_after_baseline.get(),
            "baseline scan must stop before AfterBaselineInit"
        );

        // 3. Tight cap (`Some(1)`) must also halt inside `init_baseline_poll` before reaching
        // `AfterBaselineInit` / the post-refusal `stop()` fallback.
        reached_after_baseline.set(false);
        let (mut it_lo, mut ax_lo) = make_state();
        let calls_lo = Cell::new(0usize);
        let stop_lo = || {
            let n = calls_lo.get() + 1;
            calls_lo.set(n);
            n >= 2
        };
        let res_lo = normalize_within(
            &base_axioms,
            &mut it_lo,
            &mut ax_lo,
            Some(1),
            &stop_lo,
            allowed,
            ORDER_RELATIONS,
            true,
            true,
        );
        assert!(
            matches!(res_lo, Err(Halt::Stopped)),
            "expected Halt::Stopped during bounded baseline scan under 1-byte cap, got {:?}",
            res_lo.err()
        );
        assert_eq!(
            calls_lo.get(),
            2,
            "expected entry poll plus one baseline scan poll, got {}",
            calls_lo.get()
        );
        assert!(
            !reached_after_baseline.get(),
            "1-byte cap must halt inside init_baseline_poll before AfterBaselineInit / budget.check"
        );
    }

    #[test]
    fn wide_rooted_probe_polls_stop_before_counting_probe() {
        use std::cell::Cell;
        use std::rc::Rc;

        struct ClearHook;
        impl Drop for ClearHook {
            fn drop(&mut self) {
                PER_HOLDER_PHASE_HOOK.with(|h| *h.borrow_mut() = None);
            }
        }
        let _guard = ClearHook;

        let r = self::role("r");
        let mut wide_owned = Vec::new();
        let disjuncts = (0..1000).map(|i| c(&format!("W{i}"))).collect();
        wide_owned.push(AxiomKind::SubClassOf(
            c("A"),
            ClassExpression::ObjectUnionOf(disjuncts),
        ));
        wide_owned.push(union());
        wide_owned.push(AxiomKind::SubClassOf(
            c("A"),
            ClassExpression::ObjectHasSelf(r.clone()),
        ));
        wide_owned.push(AxiomKind::SubClassOf(
            c("A"),
            ClassExpression::ObjectMaxCardinality(2, r.clone(), None),
        ));
        wide_owned.push(AxiomKind::SubClassOf(
            c("M"),
            ClassExpression::ObjectMinCardinality(2, r.clone(), Some(Box::new(c("F")))),
        ));
        let wide_axioms: Vec<&AxiomKind> = wide_owned.iter().collect();

        let stop_flag = Rc::new(Cell::new(false));
        let probe_visited = Rc::new(Cell::new(0usize));
        {
            let stop_flag = Rc::clone(&stop_flag);
            let probe_visited = Rc::clone(&probe_visited);
            PER_HOLDER_PHASE_HOOK.with(|h| {
                *h.borrow_mut() = Some(Box::new(move |phase| match phase {
                    PerHolderPhase::AfterEntryPoll => stop_flag.set(true),
                    PerHolderPhase::CountingProbe(n) => probe_visited.set(n),
                    _ => {}
                }));
            });
        }
        let mut it = Interner::new();
        let mut ax = Axioms::default();
        let stop_cb = {
            let stop_flag = Rc::clone(&stop_flag);
            move || stop_flag.get()
        };
        let rooted_allowed = Allowed {
            counting: true,
            rooted: true,
            order: false,
            ..Allowed::default()
        };
        let err = normalize_within(
            &wide_axioms,
            &mut it,
            &mut ax,
            None,
            &stop_cb,
            rooted_allowed,
            ORDER_RELATIONS,
            true,
            true,
        );
        assert!(
            matches!(err, Err(Halt::Stopped)),
            "expected Halt::Stopped inside wide rooted probe, got {:?}",
            err.err()
        );
        assert_eq!(
            probe_visited.get(),
            0,
            "rooted probe must stop inside the wide disjunction before entering counting probe (visited {})",
            probe_visited.get()
        );

        // Verify polled individual detection matches `index::holds_individual` on
        // declarations, anonymous individuals, empty enumerations, and deep nesting > 256.
        let check_parity = |ax: &AxiomKind, expected: bool| {
            let mut ticks = 0usize;
            let polled = super::super::index::holds_individual_poll(ax, &mut || {
                ticks += 1;
                Ok::<(), Halt>(())
            })
            .unwrap();
            assert_eq!(polled, expected);
            assert_eq!(polled, super::super::index::holds_individual(ax));
            assert!(ticks > 0);
        };
        let decl_ind = AxiomKind::Declaration(Entity::NamedIndividual(NamedIndividual::new(
            "http://ex.org/i1",
        )));
        check_parity(&decl_ind, true);
        let decl_cls = AxiomKind::Declaration(Entity::Class(Class::new("http://ex.org/C")));
        check_parity(&decl_cls, false);
        let anon_assert = AxiomKind::ClassAssertion(c("A"), Individual::anonymous("b0"));
        check_parity(&anon_assert, true);
        let empty_one_of = AxiomKind::SubClassOf(
            c("A"),
            ClassExpression::ObjectOneOf(std::collections::BTreeSet::new()),
        );
        check_parity(&empty_one_of, false);
        let mut deep = ClassExpression::ObjectHasValue(
            r,
            Individual::Named(NamedIndividual::new("http://ex.org/i_deep")),
        );
        for _ in 0..300 {
            deep = ClassExpression::ObjectComplementOf(Box::new(deep));
        }
        let deep_ax = AxiomKind::SubClassOf(c("A"), deep);
        check_parity(&deep_ax, true);
    }

    #[test]
    fn positive_intersection_scratch_pre_admits_before_allocation() {
        let r = self::role("r");
        let allowed = Allowed {
            counting: true,
            order: false,
            ..Allowed::default()
        };
        let base_axioms = vec![
            union(),
            AxiomKind::SubClassOf(c("A"), ClassExpression::ObjectHasSelf(r.clone())),
            AxiomKind::SubClassOf(
                c("A"),
                ClassExpression::ObjectMaxCardinality(2, r.clone(), None),
            ),
        ];

        // Positive intersection lowering must pre-admit its exact-capacity `Vec<Ex>`
        // BEFORE allocating it. Including `owl:Nothing` causes `conj_checked` to return
        // `BOTTOM` without calling `check_budget` on any child, so only pre-allocation
        // admission can catch an oversized `es` buffer (4001 * 4 = 16,004 bytes > 12 KiB).
        let width = 4000usize;
        let mut inter_set: std::collections::BTreeSet<ClassExpression> =
            (0..width).map(|i| c(&format!("P{i}"))).collect();
        inter_set.insert(ClassExpression::Class(Class::nothing()));
        let mut inter_owned = base_axioms;
        inter_owned.push(AxiomKind::SubClassOf(
            c("A"),
            ClassExpression::ObjectIntersectionOf(inter_set),
        ));
        let inter_refs: Vec<&AxiomKind> = inter_owned.iter().collect();

        let mut it_inter = Interner::new();
        let mut ax_inter = Axioms::default();
        for i in 0..width {
            it_inter.class(&Class::new(format!("http://ex.org/P{i}")));
        }
        for name in ["A", "B", "C"] {
            it_inter.class(&Class::new(format!("http://ex.org/{name}")));
        }
        let r_prop = ObjectProperty::new("http://ex.org/r");
        it_inter.role(RoleName::Object(r_prop.clone()));
        it_inter.role(RoleName::Inverse(r_prop));
        for k in &inter_refs {
            it_inter.scope_axiom(k);
        }
        it_inter.reserve_nodes(512);
        let base_inter = it_inter.core_bytes() + ax_inter.bytes();
        let cap_inter = base_inter + 12 * 1024;
        let inter_res = normalize_within(
            &inter_refs,
            &mut it_inter,
            &mut ax_inter,
            Some(cap_inter),
            &|| false,
            allowed,
            ORDER_RELATIONS,
            true,
            true,
        );
        assert!(
            matches!(inter_res, Err(Halt::Memory(used)) if used > cap_inter),
            "positive intersection scratch vector (16 KiB) must be refused before allocation under cap {cap_inter}, got {:?}",
            inter_res.err()
        );
    }

    #[test]
    fn owned_expression_payload_charged_during_witness_admission() {
        let r = self::role("r");
        let r_prop = ObjectProperty::new("http://ex.org/r");
        let allowed = Allowed {
            counting: true,
            order: false,
            ..Allowed::default()
        };
        let base_axioms = vec![
            union(),
            AxiomKind::SubClassOf(c("A"), ClassExpression::ObjectHasSelf(r.clone())),
            AxiomKind::SubClassOf(
                c("A"),
                ClassExpression::ObjectMaxCardinality(2, r.clone(), None),
            ),
        ];

        // Owned heap payloads kept live during witness construction (such as the cloned
        // class expression in `DisjointUnion(C_large, [>=64 r.F, G])`) must be charged
        // alongside witness admission. Pre-interning `C_large` and all scopes isolates
        // the owned clone from retained interner growth.
        let large_iri = format!("http://ex.org/Large_{}", "x".repeat(16 * 1024));
        let large_class = Class::new(large_iri);
        let short_class = Class::new("http://ex.org/Short");
        let witness_rhs =
            ClassExpression::ObjectMinCardinality(MAX_MIN, r.clone(), Some(Box::new(c("F"))));

        let make_du_base = |axioms: &[&AxiomKind]| -> (Interner, Axioms, usize, usize) {
            let mut it = Interner::new();
            let ax = Axioms::default();
            for name in ["A", "B", "C", "F", "G", "Short"] {
                it.class(&Class::new(format!("http://ex.org/{name}")));
            }
            it.class(&large_class);
            it.role(RoleName::Object(r_prop.clone()));
            it.role(RoleName::Inverse(r_prop.clone()));
            for k in axioms {
                it.scope_axiom(k);
            }
            it.reserve_nodes(512);
            let nodes_before = it.len();
            let base = it.core_bytes() + ax.bytes();
            (it, ax, nodes_before, base)
        };

        let mut short_owned = base_axioms.clone();
        short_owned.push(AxiomKind::DisjointUnion(
            short_class,
            vec![witness_rhs.clone(), c("G")].into(),
        ));
        let short_refs: Vec<&AxiomKind> = short_owned.iter().collect();
        let (mut it_short, mut ax_short, _, base_short) = make_du_base(&short_refs);
        let short_res = normalize_within(
            &short_refs,
            &mut it_short,
            &mut ax_short,
            Some(base_short + 18 * 1024),
            &|| false,
            allowed,
            ORDER_RELATIONS,
            true,
            true,
        );
        assert!(
            short_res.as_ref().is_ok_and(|o| o.is_some()),
            "short DisjointUnion with >=64 witness must fit under base + 18 KiB, got {:?}",
            short_res.err()
        );

        let mut large_owned = base_axioms;
        large_owned.push(AxiomKind::DisjointUnion(
            large_class.clone(),
            vec![witness_rhs, c("G")].into(),
        ));
        let large_refs: Vec<&AxiomKind> = large_owned.iter().collect();
        let (mut it_large, mut ax_large, nodes_large_before, base_large) =
            make_du_base(&large_refs);
        let cap_large = base_large + 18 * 1024;
        let large_res = normalize_within(
            &large_refs,
            &mut it_large,
            &mut ax_large,
            Some(cap_large),
            &|| false,
            allowed,
            ORDER_RELATIONS,
            true,
            true,
        );
        assert!(
            matches!(large_res, Err(Halt::Memory(used)) if used > cap_large),
            "DisjointUnion with live 16 KiB owned class clone + >=64 witness must refuse under cap {cap_large}, got {:?}",
            large_res.err()
        );
        assert!(
            it_large.len() < nodes_large_before + 16,
            "DisjointUnion large-class witness refused only after interning {} extra nodes",
            it_large.len().saturating_sub(nodes_large_before)
        );

        // Borrowed large fillers in `SubClassOf(A, >=64 r.F_large)` and
        // `DisjointUnion(Short, [<=1 r.F_large, G])` are not cloned into scratch buffers,
        // so pre-interning `F_large` (24 KiB IRI) fits within `base + 18 KiB`.
        let large_filler_iri = format!("http://ex.org/Filler_{}", "f".repeat(24 * 1024));
        let large_filler = Class::new(large_filler_iri);
        let large_filler_witness = ClassExpression::ObjectMinCardinality(
            MAX_MIN,
            r.clone(),
            Some(Box::new(ClassExpression::Class(large_filler.clone()))),
        );
        let mut borrowed_owned = vec![
            union(),
            AxiomKind::SubClassOf(c("A"), ClassExpression::ObjectHasSelf(r.clone())),
            AxiomKind::SubClassOf(
                c("A"),
                ClassExpression::ObjectMaxCardinality(2, r.clone(), None),
            ),
            AxiomKind::SubClassOf(c("A"), large_filler_witness),
        ];
        let borrowed_refs: Vec<&AxiomKind> = borrowed_owned.iter().collect();
        let mut it_bor = Interner::new();
        let mut ax_bor = Axioms::default();
        for name in ["A", "B", "C", "G", "Short"] {
            it_bor.class(&Class::new(format!("http://ex.org/{name}")));
        }
        it_bor.class(&large_filler);
        it_bor.role(RoleName::Object(r_prop.clone()));
        it_bor.role(RoleName::Inverse(r_prop.clone()));
        for k in &borrowed_refs {
            it_bor.scope_axiom(k);
        }
        it_bor.reserve_nodes(512);
        let base_bor = it_bor.core_bytes() + ax_bor.bytes();
        let bor_res = normalize_within(
            &borrowed_refs,
            &mut it_bor,
            &mut ax_bor,
            Some(base_bor + 18 * 1024),
            &|| false,
            allowed,
            ORDER_RELATIONS,
            true,
            true,
        );
        assert!(
            bor_res.as_ref().is_ok_and(|o| o.is_some()),
            "borrowed pre-interned 24 KiB filler in SubClassOf(A, >=64 r.F_large) must not clone F_large, got {:?}",
            bor_res.err()
        );
        borrowed_owned.pop();
        borrowed_owned.push(AxiomKind::DisjointUnion(
            Class::new("http://ex.org/Short"),
            vec![
                ClassExpression::ObjectMaxCardinality(
                    1,
                    r,
                    Some(Box::new(ClassExpression::Class(large_filler.clone()))),
                ),
                c("G"),
            ]
            .into(),
        ));
        let du_bor_refs: Vec<&AxiomKind> = borrowed_owned.iter().collect();
        let mut it_du_bor = Interner::new();
        let mut ax_du_bor = Axioms::default();
        for name in ["A", "B", "C", "G", "Short"] {
            it_du_bor.class(&Class::new(format!("http://ex.org/{name}")));
        }
        it_du_bor.class(&large_filler);
        it_du_bor.role(RoleName::Object(r_prop.clone()));
        it_du_bor.role(RoleName::Inverse(r_prop));
        for k in &du_bor_refs {
            it_du_bor.scope_axiom(k);
        }
        it_du_bor.reserve_nodes(512);
        let base_du_bor = it_du_bor.core_bytes() + ax_du_bor.bytes();
        let du_bor_res = normalize_within(
            &du_bor_refs,
            &mut it_du_bor,
            &mut ax_du_bor,
            Some(base_du_bor + 18 * 1024),
            &|| false,
            allowed,
            ORDER_RELATIONS,
            true,
            true,
        );
        assert!(
            du_bor_res.as_ref().is_ok_and(|o| o.is_some()),
            "DisjointUnion with borrowed 24 KiB filler must not clone Multiset<ClassExpression>, got {:?}",
            du_bor_res.err()
        );
    }

    #[test]
    fn diagonal_rules_budget_charges_live_taken_flags() {
        use std::cell::Cell;
        use std::rc::Rc;

        struct ClearHook;
        impl Drop for ClearHook {
            fn drop(&mut self) {
                PER_HOLDER_PHASE_HOOK.with(|h| *h.borrow_mut() = None);
            }
        }
        let _guard = ClearHook;

        let r = self::role("r");
        let r_prop = ObjectProperty::new("http://ex.org/r");
        let allowed = Allowed {
            counting: true,
            order: false,
            ..Allowed::default()
        };

        let atmost_count = 400usize;
        let mut unpadded_owned = vec![
            union(),
            AxiomKind::SubClassOf(c("A"), ClassExpression::ObjectHasSelf(r.clone())),
            AxiomKind::SubClassOf(
                c("M"),
                ClassExpression::ObjectMinCardinality(2, r.clone(), Some(Box::new(c("F")))),
            ),
        ];
        for i in 0..atmost_count {
            unpadded_owned.push(AxiomKind::SubClassOf(
                c("A"),
                ClassExpression::ObjectMaxCardinality(
                    1,
                    r.clone(),
                    Some(Box::new(c(&format!("Q{i}")))),
                ),
            ));
        }

        let mut padded_owned = unpadded_owned.clone();
        let decl = AxiomKind::Declaration(Entity::Class(Class::new("http://ex.org/A")));
        for _ in 0..65_536 {
            padded_owned.push(decl.clone());
        }
        let unpadded_refs: Vec<&AxiomKind> = unpadded_owned.iter().collect();
        let padded_refs: Vec<&AxiomKind> = padded_owned.iter().collect();

        let make_base = |axioms: &[&AxiomKind]| -> (Interner, Axioms, usize) {
            let mut it = Interner::new();
            let ax = Axioms::default();
            for name in ["A", "B", "C", "M", "F"] {
                it.class(&Class::new(format!("http://ex.org/{name}")));
            }
            for i in 0..atmost_count {
                it.class(&Class::new(format!("http://ex.org/Q{i}")));
            }
            it.role(RoleName::Object(r_prop.clone()));
            it.role(RoleName::Inverse(r_prop.clone()));
            for k in axioms {
                it.scope_axiom(k);
            }
            it.reserve_nodes(2048);
            let base = it.core_bytes() + ax.bytes();
            (it, ax, base)
        };

        // 1. Without the 64 KiB `taken` padding, the entire pass including
        // `DiagonalRules::add` fits under `base + 100 KiB`.
        let (mut it_unpad, mut ax_unpad, base_unpad) = make_base(&unpadded_refs);
        let unpad_res = normalize_within(
            &unpadded_refs,
            &mut it_unpad,
            &mut ax_unpad,
            Some(base_unpad + 100 * 1024),
            &|| false,
            allowed,
            ORDER_RELATIONS,
            true,
            true,
        );
        assert!(
            unpad_res.as_ref().is_ok_and(|o| o.is_some()),
            "unpadded self-count pass must fit under base + 100 KiB, got {:?}",
            unpad_res.err()
        );

        // 2. With 65,536 skipped declarations keeping `taken` (~64 KiB) alive into
        // `DiagonalRules::add`, `base + 100 KiB` allows normalization and
        // `active_self_roles` to pass, then fails at diagonal construction.
        let reached_diagonal = Rc::new(Cell::new(false));
        {
            let reached = Rc::clone(&reached_diagonal);
            PER_HOLDER_PHASE_HOOK.with(|h| {
                *h.borrow_mut() = Some(Box::new(move |phase| {
                    if phase == PerHolderPhase::BeforeDiagonalRules {
                        reached.set(true);
                    }
                }));
            });
        }
        let (mut it_pad, mut ax_pad, base_pad) = make_base(&padded_refs);
        let cap_pad = base_pad + 100 * 1024;
        let pad_res = normalize_within(
            &padded_refs,
            &mut it_pad,
            &mut ax_pad,
            Some(cap_pad),
            &|| false,
            allowed,
            ORDER_RELATIONS,
            true,
            true,
        );
        assert!(
            reached_diagonal.get(),
            "padded pass must pass normalization and reach DiagonalRules::add under cap {cap_pad}; err={:?}",
            pad_res.err()
        );
        assert!(
            matches!(pad_res, Err(Halt::Memory(used)) if used > cap_pad),
            "DiagonalRules::add must charge live taken flags (~64 KiB) and refuse under cap {cap_pad}, got {:?}",
            pad_res.err()
        );
    }

    #[test]
    fn bulk_admission_reserves_exact_non_power_of_two_batch() {
        use std::cell::Cell;
        use std::rc::Rc;

        struct ClearHook;
        impl Drop for ClearHook {
            fn drop(&mut self) {
                PER_HOLDER_PHASE_HOOK.with(|h| *h.borrow_mut() = None);
            }
        }
        let _guard = ClearHook;

        let count = 1025usize;
        let r = self::role("r");
        let r_prop = ObjectProperty::new("http://ex.org/r");
        let allowed = Allowed {
            counting: true,
            order: false,
            ..Allowed::default()
        };

        // 1. Holder-conditional (`self+counting`) pass with a 1,025-operand negative union.
        // Without a single reserve, repeated pushes double `out.subs` to 2,048 slots
        // (16,384 B) even though preflight only admitted 1,025 slots (8,200 B), causing
        // `all.extend` (~25.4 KiB) to fail before `BeforeDiagonalRules` under a 22 KiB cap.
        // With the admitted batch reserved once, `all.extend` (~17.2 KiB) fits and the pass
        // reaches `BeforeDiagonalRules`.
        let union_ops: std::collections::BTreeSet<ClassExpression> =
            (0..count).map(|i| c(&format!("BulkU{i}"))).collect();
        let neg_union_expr = ClassExpression::ObjectUnionOf(union_ops);
        let union_axioms_owned = [
            union(),
            AxiomKind::SubClassOf(c("A"), ClassExpression::ObjectHasSelf(r.clone())),
            AxiomKind::SubClassOf(
                c("A"),
                ClassExpression::ObjectMaxCardinality(2, r.clone(), None),
            ),
            AxiomKind::SubClassOf(
                neg_union_expr.clone(),
                ClassExpression::ObjectUnionOf([c("B"), c("C")].into_iter().collect()),
            ),
        ];
        let union_refs: Vec<&AxiomKind> = union_axioms_owned.iter().collect();
        let mut it = Interner::new();
        let mut ax = Axioms::default();
        for name in ["A", "B", "C"] {
            it.class(&Class::new(format!("http://ex.org/{name}")));
        }
        for i in 0..count {
            it.class(&Class::new(format!("http://ex.org/BulkU{i}")));
        }
        it.role(RoleName::Object(r_prop.clone()));
        it.role(RoleName::Inverse(r_prop.clone()));
        for k in &union_refs {
            it.scope_axiom(k);
        }
        it.reserve_nodes(512);
        let reached_diagonal = Rc::new(Cell::new(false));
        {
            let reached = Rc::clone(&reached_diagonal);
            PER_HOLDER_PHASE_HOOK.with(|h| {
                *h.borrow_mut() = Some(Box::new(move |phase| {
                    if phase == PerHolderPhase::BeforeDiagonalRules {
                        reached.set(true);
                    }
                }));
            });
        }
        let base_pass = it.core_bytes() + ax.bytes();
        let cap_pass = base_pass + 22 * 1024;
        let pass_res = normalize_within(
            &union_refs,
            &mut it,
            &mut ax,
            Some(cap_pass),
            &|| false,
            allowed,
            ORDER_RELATIONS,
            true,
            true,
        );
        assert!(
            reached_diagonal.get(),
            "1,025-operand negative union must reserve admitted capacity so normalization and all.extend fit under cap {cap_pass} and reach BeforeDiagonalRules; err={:?}",
            pass_res.err()
        );

        // 2. Direct negative union check at a tight cap between admitted overlap
        // (1,025 * 8 + 1,025 * 4 = 12,300 B) and repeated-push growth (16,384 + 4,100 = 20,484 B).
        let mut it_u = Interner::new();
        let ax_u = Axioms::default();
        for i in 0..count {
            it_u.class(&Class::new(format!("http://ex.org/BulkU{i}")));
        }
        it_u.reserve_nodes(64);
        let base_u = it_u.core_bytes() + ax_u.bytes();
        let cap_u = base_u + 14 * 1024;
        let mut budget_u = super::super::horn::PairBudget::new(Some(cap_u), &ax_u);
        let mut work_u = 0usize;
        let mut n_u = Norm {
            it: &mut it_u,
            out: Out::default(),
            counting: true,
            rooted: false,
            diagonals_allowed: true,
            per_holder: true,
            order: false,
            data: false,
            card_atoms: None,
            values: None,
            split_named_one_of: false,
            role_schema: false,
            budget: Some(&mut budget_u),
            scratch_bytes: 0,
            stop: &|| false,
            work: &mut work_u,
            halt: None,
        };
        let res_u = n_u.neg(&neg_union_expr, 0);
        assert!(
            res_u.is_ok(),
            "negative union of 1,025 classes must succeed under cap {cap_u}, got {:?}",
            res_u.err()
        );
        assert_eq!(n_u.out.subs.len(), count);
        assert_eq!(
            n_u.out.subs.capacity(),
            count,
            "negative union must reserve exact admitted batch ({count}), not double to {}",
            n_u.out.subs.capacity()
        );
        assert!(
            base_u + n_u.out.bytes_fast() <= cap_u,
            "negative union output bytes {} exceeded cap delta {}",
            n_u.out.bytes_fast(),
            cap_u - base_u
        );

        // 2b. Tight cap below admitted overlap (11 KiB < 12,300 B) must refuse before growing `out.subs`.
        let cap_u_refuse = base_u + 11 * 1024;
        let mut budget_ur = super::super::horn::PairBudget::new(Some(cap_u_refuse), &ax_u);
        let mut work_ur = 0usize;
        let mut n_ur = Norm {
            it: &mut it_u,
            out: Out::default(),
            counting: true,
            rooted: false,
            diagonals_allowed: true,
            per_holder: true,
            order: false,
            data: false,
            card_atoms: None,
            values: None,
            split_named_one_of: false,
            role_schema: false,
            budget: Some(&mut budget_ur),
            scratch_bytes: 0,
            stop: &|| false,
            work: &mut work_ur,
            halt: None,
        };
        assert!(n_ur.neg(&neg_union_expr, 0).is_err());
        assert!(matches!(n_ur.halt, Some(Halt::Memory(used)) if used > cap_u_refuse));
        assert_eq!(
            n_ur.out.subs.capacity(),
            0,
            "preflight refusal must happen before allocating out.subs"
        );

        // 3. Negative nominal enumeration (`ObjectOneOf`) with 1,025 individuals.
        let one_of_inds: std::collections::BTreeSet<Individual> = (0..count)
            .map(|i| Individual::Named(NamedIndividual::new(format!("http://ex.org/ind{i}"))))
            .collect();
        let neg_one_of_expr = ClassExpression::ObjectOneOf(one_of_inds.clone());
        let mut it_o = Interner::new();
        let ax_o = Axioms::default();
        for ind in &one_of_inds {
            it_o.individual(ind);
        }
        it_o.reserve_nodes(64);
        let base_o = it_o.core_bytes() + ax_o.bytes();
        let cap_o = base_o + 14 * 1024;
        let mut budget_o = super::super::horn::PairBudget::new(Some(cap_o), &ax_o);
        let mut work_o = 0usize;
        let mut n_o = Norm {
            it: &mut it_o,
            out: Out::default(),
            counting: true,
            rooted: true,
            diagonals_allowed: true,
            per_holder: true,
            order: false,
            data: false,
            card_atoms: None,
            values: None,
            split_named_one_of: false,
            role_schema: false,
            budget: Some(&mut budget_o),
            scratch_bytes: 0,
            stop: &|| false,
            work: &mut work_o,
            halt: None,
        };
        let res_o = n_o.neg(&neg_one_of_expr, 0);
        assert!(
            res_o.is_ok(),
            "negative nominal enumeration of 1,025 individuals must succeed under cap {cap_o}, got {:?}",
            res_o.err()
        );
        assert_eq!(n_o.out.subs.len(), count);
        assert_eq!(
            n_o.out.subs.capacity(),
            count,
            "negative nominal enumeration must reserve exact admitted batch ({count}), not double to {}",
            n_o.out.subs.capacity()
        );
        assert!(
            base_o + n_o.out.bytes_fast() <= cap_o,
            "negative nominal enumeration output bytes {} exceeded cap delta {}",
            n_o.out.bytes_fast(),
            cap_o - base_o
        );

        // 4. Equivalent object properties with 1,025 distinct properties.
        let props: std::collections::BTreeSet<ObjectPropertyExpression> = (0..count)
            .map(|i| {
                ObjectPropertyExpression::Property(ObjectProperty::new(format!(
                    "http://ex.org/p{i}"
                )))
            })
            .collect();
        let equiv_props_ax = AxiomKind::EquivalentObjectProperties(props);
        let mut it_p = Interner::new();
        let ax_p = Axioms::default();
        for i in 0..count {
            let p = ObjectProperty::new(format!("http://ex.org/p{i}"));
            it_p.role(RoleName::Object(p.clone()));
            it_p.role(RoleName::Inverse(p));
        }
        let base_p = it_p.core_bytes() + ax_p.bytes();
        let cap_p = base_p + 14 * 1024;
        let mut budget_p = super::super::horn::PairBudget::new(Some(cap_p), &ax_p);
        let mut work_p = 0usize;
        let mut n_p = Norm {
            it: &mut it_p,
            out: Out::default(),
            counting: true,
            rooted: false,
            diagonals_allowed: true,
            per_holder: true,
            order: false,
            data: false,
            card_atoms: None,
            values: None,
            split_named_one_of: false,
            role_schema: false,
            budget: Some(&mut budget_p),
            scratch_bytes: 0,
            stop: &|| false,
            work: &mut work_p,
            halt: None,
        };
        let res_p = n_p.role_axiom(&equiv_props_ax);
        assert!(
            res_p.is_ok(),
            "equivalent object properties of 1,025 roles must succeed under cap {cap_p}, got {:?}",
            res_p.err()
        );
        assert_eq!(n_p.out.role_subs.len(), count);
        assert_eq!(
            n_p.out.role_subs.capacity(),
            count,
            "equivalent object properties must reserve exact admitted batch ({count}), not double to {}",
            n_p.out.role_subs.capacity()
        );
        assert!(
            base_p + n_p.out.bytes_fast() <= cap_p,
            "equivalent object properties output bytes {} exceeded cap delta {}",
            n_p.out.bytes_fast(),
            cap_p - base_p
        );
    }

    #[test]
    fn negative_intersection_second_pass_polls_stop() {
        use std::cell::Cell;
        use std::rc::Rc;

        struct ClearHook;
        impl Drop for ClearHook {
            fn drop(&mut self) {
                PER_HOLDER_PHASE_HOOK.with(|h| *h.borrow_mut() = None);
            }
        }
        let _guard = ClearHook;

        let r = self::role("r");
        let r_prop = ObjectProperty::new("http://ex.org/r");
        let width = 2048usize;
        let mut conjuncts: std::collections::BTreeSet<ClassExpression> =
            (0..width).map(|i| c(&format!("NegInterP{i}"))).collect();
        conjuncts.insert(ClassExpression::ObjectMaxCardinality(
            1,
            r.clone(),
            Some(Box::new(c("F"))),
        ));
        let wide_owned = [
            union(),
            AxiomKind::SubClassOf(c("A"), ClassExpression::ObjectHasSelf(r.clone())),
            AxiomKind::SubClassOf(
                c("A"),
                ClassExpression::ObjectMaxCardinality(2, r.clone(), None),
            ),
            AxiomKind::SubClassOf(
                ClassExpression::ObjectSomeValuesFrom(
                    r,
                    Box::new(ClassExpression::ObjectIntersectionOf(conjuncts)),
                ),
                c("B"),
            ),
        ];
        let wide_refs: Vec<&AxiomKind> = wide_owned.iter().collect();

        let in_wide_axiom = Rc::new(Cell::new(false));
        {
            let in_wide = Rc::clone(&in_wide_axiom);
            PER_HOLDER_PHASE_HOOK.with(|h| {
                *h.borrow_mut() = Some(Box::new(move |phase| {
                    if phase == PerHolderPhase::ClassAxiom(4) {
                        in_wide.set(true);
                    }
                }));
            });
        }

        // The 2,049-operand counting pass takes 8..=9 polls (NORM_POLL = 256).
        // With a polled second pass (another 8 polls), poll #11 fires inside the
        // second partition pass before normalizing any plain operand into `it`.
        // Without polling in the second pass, poll #11 is reached only after
        // normalizing >= 256 plain operands into `it.classes`.
        let wide_polls = Cell::new(0usize);
        let stop_cb = || {
            if !in_wide_axiom.get() {
                return false;
            }
            let n = wide_polls.get() + 1;
            wide_polls.set(n);
            n >= 11
        };

        let mut it = Interner::new();
        let mut ax = Axioms::default();
        for name in ["A", "B", "C", "F"] {
            it.class(&Class::new(format!("http://ex.org/{name}")));
        }
        it.role(RoleName::Object(r_prop.clone()));
        it.role(RoleName::Inverse(r_prop));
        let allowed = Allowed {
            counting: true,
            order: false,
            ..Allowed::default()
        };
        let res = normalize_within(
            &wide_refs,
            &mut it,
            &mut ax,
            None,
            &stop_cb,
            allowed,
            ORDER_RELATIONS,
            true,
            true,
        );
        assert!(
            matches!(res, Err(Halt::Stopped)),
            "expected Halt::Stopped in second negative-intersection pass, got {:?}",
            res.err()
        );
        assert!(
            in_wide_axiom.get(),
            "must have entered the 4th class axiom containing the wide negative intersection"
        );
        let interned_plain = (0..width)
            .filter(|i| {
                it.classes
                    .get(&Class::new(format!("http://ex.org/NegInterP{i}")))
                    .is_some()
            })
            .count();
        assert_eq!(
            interned_plain, 0,
            "second negative-intersection pass must poll stop before normalizing plain operands, but {interned_plain} plain classes were already interned"
        );
    }

    #[test]
    fn r4_p1_signed_cube_normalization_respects_tight_memory_budget() {
        let r = self::role("r");
        let r_prop = ObjectProperty::new("http://ex.org/r");
        let allowed = Allowed {
            counting: true,
            order: false,
            algebraic: true,
            ..Allowed::default()
        };

        // Non-Horn witness axiom so both positive-only baseline and signed ontologies take Tier D.
        let non_horn = AxiomKind::SubClassOf(
            c("S"),
            ClassExpression::ObjectUnionOf([c("A"), c("B")].into_iter().collect()),
        );

        // Case A: `<= 4`-atom signed-cube branch (4 atoms `A, B, C, D` => 4 lazy complements).
        let small_names = ["S", "A", "B", "C", "D"];
        let small_pos_only = [
            non_horn.clone(),
            AxiomKind::SubClassOf(
                c("S"),
                ClassExpression::ObjectMinCardinality(100, r.clone(), Some(Box::new(c("A")))),
            ),
            AxiomKind::SubClassOf(
                c("S"),
                ClassExpression::ObjectMinCardinality(100, r.clone(), Some(Box::new(c("B")))),
            ),
            AxiomKind::SubClassOf(
                c("S"),
                ClassExpression::ObjectMinCardinality(100, r.clone(), Some(Box::new(c("C")))),
            ),
            AxiomKind::SubClassOf(
                c("S"),
                ClassExpression::ObjectMinCardinality(100, r.clone(), Some(Box::new(c("D")))),
            ),
        ];
        let small_signed = [
            non_horn.clone(),
            AxiomKind::SubClassOf(
                c("S"),
                ClassExpression::ObjectMinCardinality(100, r.clone(), Some(Box::new(c("A")))),
            ),
            AxiomKind::SubClassOf(
                c("S"),
                ClassExpression::ObjectMinCardinality(100, r.clone(), Some(Box::new(c("B")))),
            ),
            AxiomKind::SubClassOf(
                c("S"),
                ClassExpression::ObjectMinCardinality(100, r.clone(), Some(Box::new(c("C")))),
            ),
            AxiomKind::SubClassOf(
                c("S"),
                ClassExpression::ObjectMaxCardinality(100, r.clone(), Some(Box::new(c("D")))),
            ),
        ];

        // Case B: `5..=8`-atom signed-cube branch (6 atoms `A..F`, 3 under `Max` => `nk = 3`
        // lazy complements retained in `all.disjoint`).
        let mid_names = ["S", "A", "B", "C", "D", "E", "F"];
        let mid_pos_only = [
            non_horn.clone(),
            AxiomKind::SubClassOf(
                c("S"),
                ClassExpression::ObjectMinCardinality(100, r.clone(), Some(Box::new(c("A")))),
            ),
            AxiomKind::SubClassOf(
                c("S"),
                ClassExpression::ObjectMinCardinality(100, r.clone(), Some(Box::new(c("B")))),
            ),
            AxiomKind::SubClassOf(
                c("S"),
                ClassExpression::ObjectMinCardinality(100, r.clone(), Some(Box::new(c("C")))),
            ),
            AxiomKind::SubClassOf(
                c("S"),
                ClassExpression::ObjectMinCardinality(100, r.clone(), Some(Box::new(c("D")))),
            ),
            AxiomKind::SubClassOf(
                c("S"),
                ClassExpression::ObjectMinCardinality(100, r.clone(), Some(Box::new(c("E")))),
            ),
            AxiomKind::SubClassOf(
                c("S"),
                ClassExpression::ObjectMinCardinality(100, r.clone(), Some(Box::new(c("F")))),
            ),
        ];
        let mid_signed = [
            non_horn,
            AxiomKind::SubClassOf(
                c("S"),
                ClassExpression::ObjectMinCardinality(100, r.clone(), Some(Box::new(c("A")))),
            ),
            AxiomKind::SubClassOf(
                c("S"),
                ClassExpression::ObjectMinCardinality(100, r.clone(), Some(Box::new(c("B")))),
            ),
            AxiomKind::SubClassOf(
                c("S"),
                ClassExpression::ObjectMinCardinality(100, r.clone(), Some(Box::new(c("C")))),
            ),
            AxiomKind::SubClassOf(
                c("S"),
                ClassExpression::ObjectMaxCardinality(100, r.clone(), Some(Box::new(c("D")))),
            ),
            AxiomKind::SubClassOf(
                c("S"),
                ClassExpression::ObjectMaxCardinality(100, r.clone(), Some(Box::new(c("E")))),
            ),
            AxiomKind::SubClassOf(
                c("S"),
                ClassExpression::ObjectMaxCardinality(100, r.clone(), Some(Box::new(c("F")))),
            ),
        ];

        for (label, names, pos_only, signed_axs, min_complements) in [
            (
                "<=4 atoms",
                &small_names[..],
                &small_pos_only[..],
                &small_signed[..],
                4usize,
            ),
            (
                "5..=8 atoms",
                &mid_names[..],
                &mid_pos_only[..],
                &mid_signed[..],
                3usize,
            ),
        ] {
            let mk_state = || {
                let mut it = Interner::new();
                let ax = Axioms::default();
                for name in names {
                    it.class(&Class::new(format!("http://ex.org/{name}")));
                }
                it.role(RoleName::Object(r_prop.clone()));
                it.role(RoleName::Inverse(r_prop.clone()));
                (it, ax)
            };

            // Measure baseline fresh class count for positive-only normalization (no lazy `NotA`).
            let (mut it_pos, mut ax_pos) = mk_state();
            let pos_refs: Vec<&AxiomKind> = pos_only.iter().collect();
            let pos_norm = normalize_within(
                &pos_refs,
                &mut it_pos,
                &mut ax_pos,
                None,
                &|| false,
                allowed,
                ORDER_RELATIONS,
                true,
                true,
            )
            .expect("positive-only normalization must succeed")
            .expect("positive-only normalization must return Norm");
            // Subtract post-subset `hyp` fresh classes to get the exact fresh-class count
            // right before the signed-cube complement pass begins.
            let pos_fresh = it_pos
                .nodes
                .iter()
                .filter(|n| matches!(n, Node::Fresh(_)))
                .count();
            let pre_complement_classes = pos_fresh.saturating_sub(pos_norm.1.hyp.len());

            // Confirm unbounded signed run creates all `min_complements` lazy complement classes
            // and retains them in `ax.disjoint`.
            let signed_refs: Vec<&AxiomKind> = signed_axs.iter().collect();
            let (mut it_full, mut ax_full) = mk_state();
            let full_norm = normalize_within(
                &signed_refs,
                &mut it_full,
                &mut ax_full,
                None,
                &|| false,
                allowed,
                ORDER_RELATIONS,
                true,
                true,
            )
            .expect("unbounded signed normalization must succeed")
            .expect("signed normalization must return Norm");
            let full_non_hyp_fresh = it_full
                .nodes
                .iter()
                .filter(|n| matches!(n, Node::Fresh(_)))
                .count()
                .saturating_sub(full_norm.1.hyp.len());
            assert!(
                full_non_hyp_fresh >= pre_complement_classes + min_complements,
                "{label}: expected >= {min_complements} lazy complement classes (pre={pre_complement_classes}, full_non_hyp={full_non_hyp_fresh})"
            );
            assert!(
                ax_full.disjoint.len() >= min_complements,
                "{label}: expected >= {min_complements} disjointness pairs, got {}",
                ax_full.disjoint.len()
            );
            assert!(
                full_norm
                    .1
                    .card
                    .subset_exists
                    .iter()
                    .any(|(_, _, neg, _)| !neg.is_empty()),
                "{label}: expected signed overlap cubes with non-empty neg"
            );

            // Walk the exact cap-boundary staircase (`cap = next_used`) and verify that:
            // (1) we hit `Halt::Memory` STRICTLY AFTER the first complement class has been
            //     allocated and retained in `all.disjoint` (more `Node::Fresh` entries than
            //     `pre_complement_classes`, before `hyp` runs),
            // (2) subsequent caps strictly increase past the retained disjointness delta, and
            // (3) advancing past the final watermark succeeds with `Ok(Some(_))`.
            let mut cap = 1usize;
            let mut post_first_comp_halts: Vec<(usize, usize, usize)> = Vec::new();
            let mut reached_ok = false;
            for _step in 0..512 {
                let (mut it, mut ax) = mk_state();
                match normalize_within(
                    &signed_refs,
                    &mut it,
                    &mut ax,
                    Some(cap),
                    &|| false,
                    allowed,
                    ORDER_RELATIONS,
                    true,
                    true,
                ) {
                    Ok(Some(_)) => {
                        reached_ok = true;
                        break;
                    }
                    Ok(None) => panic!("{label}: unexpected Ok(None) at cap={cap}"),
                    Err(Halt::Memory(used)) => {
                        assert!(
                            used > cap,
                            "{label}: Halt::Memory({used}) must exceed cap={cap}"
                        );
                        let cls_count = it
                            .nodes
                            .iter()
                            .filter(|n| matches!(n, Node::Fresh(_)))
                            .count();
                        if cls_count > pre_complement_classes
                            && cls_count <= pre_complement_classes + min_complements
                        {
                            post_first_comp_halts.push((cap, used, cls_count));
                        }
                        cap = used;
                    }
                    Err(other) => panic!("{label}: unexpected halt at cap={cap}: {other:?}"),
                }
            }
            assert!(
                reached_ok,
                "{label}: staircase walk must reach Ok(Some(_)) (stopped at cap={cap})"
            );
            assert!(
                post_first_comp_halts.len() >= 2,
                "{label}: expected >= 2 distinct cap-boundary halts after 1st complement is retained (pre={pre_complement_classes}, full_non_hyp={full_non_hyp_fresh}), got {post_first_comp_halts:?}"
            );
            // At the first post-complement halt, verify that stepping cap down by 1 byte
            // from `used` still refuses with `Halt::Memory(used)` while `used` itself advances
            // strictly further (proving exact boundary sensitivity to retained `all.disjoint`).
            let (_, boundary_used, boundary_cls) = post_first_comp_halts[0];
            let (mut it_below, mut ax_below) = mk_state();
            let below = normalize_within(
                &signed_refs,
                &mut it_below,
                &mut ax_below,
                Some(boundary_used - 1),
                &|| false,
                allowed,
                ORDER_RELATIONS,
                true,
                true,
            );
            assert!(
                matches!(below, Err(Halt::Memory(u)) if u == boundary_used),
                "{label}: cap={} (1 B below boundary {boundary_used}) must halt at exact {boundary_used}, got {:?}",
                boundary_used - 1,
                below.err()
            );
            let (mut it_at, mut ax_at) = mk_state();
            let at = normalize_within(
                &signed_refs,
                &mut it_at,
                &mut ax_at,
                Some(boundary_used),
                &|| false,
                allowed,
                ORDER_RELATIONS,
                true,
                true,
            );
            match at {
                Ok(Some(_)) => {}
                Err(Halt::Memory(next_u)) => {
                    assert!(
                        next_u > boundary_used,
                        "{label}: cap={boundary_used} must advance past boundary (got {next_u}, cls={boundary_cls})"
                    );
                }
                Ok(None) => panic!("{label}: unexpected Ok(None) at cap={boundary_used}"),
                Err(other) => panic!("{label}: unexpected halt at cap={boundary_used}: {other:?}"),
            }
        }
    }
}
