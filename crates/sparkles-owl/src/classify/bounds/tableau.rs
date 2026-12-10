//! A tableau for the module of the classes that the bounds leave open.
//!
//! The run of Tier D on a module derives every consequence of every class at once, and
//! on a module with universal restrictions over inverse properties beside disjunctions
//! it passes its bound on conclusions. This module decides the same rows one
//! satisfiability test at a time, with a tableau for SRIQ(D) following Horrocks,
//! Sattler and Tobies ("Practical reasoning for very expressive description logics",
//! Logic Journal of the IGPL 8(3), 2000), Horrocks, Kutz and Sattler ("The Even More
//! Irresistible SROIQ", KR 2006) and Motik, Shearer and Horrocks ("Hypertableau
//! reasoning for description logics", JAIR 36, 2009): expansion rules for conjunctions,
//! disjunctions, universal restrictions over transitive properties and ε-eliminated
//! automata for regular property chains, at-least and at-most restrictions with the
//! choose rule, reflexive, irreflexive, asymmetric and disjoint simple properties,
//! `ObjectHasSelf` loop tracking and merging, local datatype satisfiability checks
//! through `dtcheck`, pairwise anywhere blocking, and dependency-directed backtracking.
//! It also uses the lazy unfolding and absorption of Horrocks ("Implementation and
//! optimisation techniques", chapter 9 of the Description Logic Handbook, 2003).
//!
//! *The fragment.* The module must hold only class axioms, object property axioms
//! (hierarchy, inverses, symmetry, transitivity, regular property chains, reflexivity,
//! irreflexivity, asymmetry, disjointness, functionality, domains and ranges), data
//! property axioms (hierarchy, ranges, disjointness, functionality and domains), and
//! datatype definitions. Class expressions are built from named classes with
//! intersections, unions, complements, existential, universal, number, self
//! (`ObjectHasSelf`) and data restrictions. Non-simple properties (transitive, chain
//! super-properties, or above one) in number restrictions, self restrictions, or
//! irreflexive, asymmetric, disjoint or functional axioms, non-regular chains,
//! individuals or nominals, top or bottom properties, and any other construct make
//! [`Kb::read`] decline, and the caller keeps what it had.
//!
//! *The axioms.* Every inclusion `C ⊑ D` is read as the disjunction `¬C ⊔ D` in negation
//! normal form. A disjunction with a negated class `¬A` among its disjuncts is unfolded
//! from `A`: an element with `A` takes the rest of the disjunction. One whose only
//! negative part is `∀R.¬X` with such a class in `X` is first moved to the successor,
//! as `X ⊑ ∀R⁻.rest`, and one that says an element has no `R`-successor is applied to
//! every element with one. Any other disjunction is applied to every element. Each
//! reading is equivalent to the inclusion, so an interpretation that makes a named class
//! true exactly where its name is in a label satisfies the axioms.
//!
//! *A test.* A completion tree is a tree of nodes, each with a label of concepts, and
//! edges labelled with properties closed under the hierarchy. The rules run to a tree
//! that is complete and free of clashes, which shows the root's label satisfiable with
//! every named class outside that label false at the root, or to a clash under every
//! choice, which shows it unsatisfiable. Each concept carries the choices it depends
//! on, and a clash returns to the latest choice among its dependencies. A rule that
//! makes a node runs only when no other rule applies and only at a node that no earlier
//! unblocked pair blocks (pairwise anywhere blocking).
//!
//! *The rows.* For a class `C` of the open classes the first test is `C` alone. Its
//! model leaves as candidates the classes in the root's label that the lower bound does
//! not already prove, and each candidate `D` is settled by the test of `C ⊓ ¬D`, whose
//! model again removes the candidates outside its root's label. The inclusions proved
//! are returned as axioms, which the answer's run reads beside the lower bound.
//!
//! Every test charges its nodes, labels and saved states to the caller's meter before it
//! allocates them, counts its steps against one bound for the whole call, and polls the
//! deadline and cancellation.
use super::super::dtcheck::range::{Defs, Fail, Ranges, Rid};
use super::super::dtcheck::solve::{
    Answer as DataAnswer, Atom as DataAtom, Bounds as DataBounds, Problem as DataProblem,
    Prop as DataProp, check_bounded as check_data_bounded,
};
use super::*;
use rustc_hash::FxHashMap;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;

/// The most steps of the tests of one call.
const WORK: usize = 1 << 26;
/// The most nodes of one completion tree.
const NODES: usize = 1 << 14;
/// The most members of a disjointness that is read as its pairs.
const PAIRS: usize = 64;
/// The most disjunctions that one axiom is read as.
const READINGS: usize = 64;
/// The largest number of an at-least restriction.
const LEAST: u32 = 8;
/// The most states of the role-chain automata of one module.
const MAX_NFA_STATES: usize = 4096;
/// The most cached datatype-satisfiability checks of one module.
const MAX_DATA_CACHE: usize = 1 << 14;
/// The bytes that a test reserves at a time.
const CHUNK: usize = 1 << 16;

const TOP: u32 = 0;
const BOT: u32 = 1;

/// A concept in negation normal form. The operands are concepts by their numbers.
#[derive(Clone, PartialEq, Eq, Hash)]
enum Con {
    Top,
    Bot,
    Atom(u32),
    Not(u32),
    And(Box<[u32]>),
    Or(Box<[u32]>),
    /// `∀R.C`
    All(u32, u32),
    /// `∀(NFA state q).C`, internal positive-only concept for regular property chains
    AllNfa(u32, u32),
    /// `≥n R.C`, with `∃R.C` for one
    Least(u32, u32, u32),
    /// `≤n R.C` for one or more
    Most(u32, u32, u32),
    /// `∃R.Self`
    SelfRole(u32),
    /// `¬∃R.Self`
    NotSelfRole(u32),
    /// A data restriction, index into [`Kb::data_atoms`]
    Data(u32),
}

/// What ends a test before its verdict.
enum Stop {
    /// a clash under the choices of a dependency set
    Clash(u32),
    /// past a bound of the call
    Over,
    Fail(Error),
}

impl From<Error> for Stop {
    fn from(e: Error) -> Self {
        Stop::Fail(e)
    }
}

/// Bytes reserved from the caller's meter in chunks and given back together.
struct Reserve {
    used: usize,
    reserved: usize,
}

impl Reserve {
    fn need(&mut self, bytes: usize, s: &Scratch<'_>) -> Result<(), Error> {
        let used = self.used.saturating_add(bytes);
        if used > self.reserved {
            let more = (used - self.reserved).max(CHUNK);
            s.grow(more)?;
            self.reserved += more;
        }
        self.used = used;
        Ok(())
    }

    fn release(&mut self, bytes: usize, s: &Scratch<'_>) {
        self.used = self.used.saturating_sub(bytes);
        let keep = self.used.saturating_add(CHUNK);
        if self.reserved > keep {
            s.meter.free(self.reserved - keep);
            self.reserved = keep;
        }
    }

    fn free(&mut self, s: &Scratch<'_>) {
        s.meter.free(self.reserved);
        self.reserved = 0;
        self.used = 0;
    }
}

/// The module as the tableau reads it.
struct Kb {
    cons: Vec<Con>,
    index: HashMap<Con, u32>,
    /// the negation of each concept, or `u32::MAX` before it is asked for
    neg: Vec<u32>,
    /// the qualifiers of the at-most restrictions and their negations
    quals: Vec<bool>,
    atoms: Vec<Class>,
    atom_of: HashMap<Class, u32>,
    properties: HashMap<ObjectProperty, u32>,
    /// the properties above each property, itself among them, sorted
    sup: Vec<Box<[u32]>>,
    transitive: Vec<bool>,
    /// whether each property is non-simple (transitive, chain superrole, or has one below)
    non_simple: Vec<bool>,
    /// whether each property holds a property chain at or below it
    has_chain: Vec<bool>,
    /// whether each property is reflexive (closed under `sup` and `inv`)
    reflexive: Vec<bool>,
    /// whether each property is asymmetric (symmetric in `inv`)
    asymmetric: Vec<bool>,
    /// properties disjoint from each property
    disjoint_roles: Vec<Box<[u32]>>,
    /// the transitive properties below each property
    trans_sub: Vec<Box<[u32]>>,
    /// start state in the chain NFA for each role, or `u32::MAX` when `!has_chain[r]`
    nfa_start: Vec<u32>,
    /// whether each NFA state is accepting
    nfa_accept: Vec<bool>,
    /// outgoing `(role, next_state)` transitions of each NFA state
    nfa_trans: Vec<Box<[(u32, u32)]>>,
    /// the concepts of every successor over a property
    range: Vec<Vec<u32>>,
    /// the concepts of every element of a named class
    unfold: Vec<Vec<u32>>,
    /// the concepts of every element
    global: Vec<u32>,
    /// data properties and their hierarchy, ranges, disjointness and functionality
    data_properties: HashMap<DataProperty, usize>,
    data_props: Vec<DataProp>,
    data_disjoint: Vec<(usize, usize)>,
    data_functional: Vec<bool>,
    /// undirected neighbours of each data property (super, sub, disjoint) for component slicing
    data_adj: Vec<Box<[usize]>>,
    /// interned datatype ranges and datatype definitions
    ranges: Ranges,
    data_defs: Defs,
    data_atoms: Vec<DataAtom>,
    data_atom_of: HashMap<(u8, usize, u64, Rid), u32>,
    data_cache: HashMap<Box<[u32]>, bool>,
    mem: Reserve,
}

fn data_atom_key(a: DataAtom) -> (u8, usize, u64, Rid) {
    match a {
        DataAtom::AtLeast(d, n, r) => (0, d, n, r),
        DataAtom::AtMost(d, n, r) => (1, d, n, r),
    }
}

fn data_atom_prop(a: DataAtom) -> usize {
    match a {
        DataAtom::AtLeast(d, ..) | DataAtom::AtMost(d, ..) => d,
    }
}

fn data_atom_with_prop(a: DataAtom, d: usize) -> DataAtom {
    match a {
        DataAtom::AtLeast(_, n, r) => DataAtom::AtLeast(d, n, r),
        DataAtom::AtMost(_, n, r) => DataAtom::AtMost(d, n, r),
    }
}

fn inv(r: u32) -> u32 {
    r ^ 1
}

impl Kb {
    fn intern(&mut self, c: Con, s: &Scratch<'_>) -> Result<u32, Error> {
        if let Some(&at) = self.index.get(&c) {
            return Ok(at);
        }
        let parts = match &c {
            Con::And(cs) | Con::Or(cs) => cs.len() * size_of::<u32>(),
            _ => 0,
        };
        // the concept is held by the list and by the index, with its negation and mark
        self.mem
            .need(4 * size_of::<Con>() + 2 * parts + 4 * size_of::<u32>(), s)?;
        let at = self.cons.len() as u32;
        self.cons.push(c.clone());
        self.index.insert(c, at);
        self.neg.push(u32::MAX);
        self.quals.push(false);
        Ok(at)
    }

    fn and(&mut self, cs: Vec<u32>, s: &Scratch<'_>) -> Result<u32, Error> {
        let mut flat = Vec::with_capacity(cs.len());
        for c in cs {
            match &self.cons[c as usize] {
                Con::Top => {}
                Con::Bot => return Ok(BOT),
                Con::And(inner) => flat.extend_from_slice(inner),
                _ => flat.push(c),
            }
        }
        flat.sort_unstable();
        flat.dedup();
        match flat.len() {
            0 => Ok(TOP),
            1 => Ok(flat[0]),
            _ => self.intern(Con::And(flat.into()), s),
        }
    }

    fn or(&mut self, cs: Vec<u32>, s: &Scratch<'_>) -> Result<u32, Error> {
        let mut flat = Vec::with_capacity(cs.len());
        for c in cs {
            match &self.cons[c as usize] {
                Con::Bot => {}
                Con::Top => return Ok(TOP),
                Con::Or(inner) => flat.extend_from_slice(inner),
                _ => flat.push(c),
            }
        }
        flat.sort_unstable();
        flat.dedup();
        match flat.len() {
            0 => Ok(BOT),
            1 => Ok(flat[0]),
            _ => self.intern(Con::Or(flat.into()), s),
        }
    }

    fn all(&mut self, r: u32, c: u32, s: &Scratch<'_>) -> Result<u32, Error> {
        if c == TOP {
            return Ok(TOP);
        }
        self.intern(Con::All(r, c), s)
    }

    fn all_nfa(&mut self, q: u32, c: u32, s: &Scratch<'_>) -> Result<u32, Error> {
        if c == TOP {
            return Ok(TOP);
        }
        self.intern(Con::AllNfa(q, c), s)
    }

    fn data_con(&mut self, atom: DataAtom, s: &Scratch<'_>) -> Result<u32, Error> {
        match atom {
            DataAtom::AtLeast(_, 0, _) => return Ok(TOP),
            DataAtom::AtLeast(_, _, r) if r == Ranges::EMPTY => return Ok(BOT),
            DataAtom::AtMost(_, _, r) if r == Ranges::EMPTY => return Ok(TOP),
            _ => {}
        }
        let key = data_atom_key(atom);
        let id = if let Some(&id) = self.data_atom_of.get(&key) {
            id
        } else {
            self.mem.need(
                2 * size_of::<DataAtom>() + 2 * size_of::<((u8, usize, u64, Rid), u32)>(),
                s,
            )?;
            let id = self.data_atoms.len() as u32;
            self.data_atoms.push(atom);
            self.data_atom_of.insert(key, id);
            id
        };
        self.intern(Con::Data(id), s)
    }

    fn data_range(&mut self, r: &DataRange, s: &Scratch<'_>) -> Result<Option<Rid>, Error> {
        let added = Cell::new(0usize);
        let stop = || poll(s.limits).is_err();
        let admit = |bytes: usize| {
            if s.meter.grow(bytes) {
                added.set(added.get().saturating_add(bytes));
                true
            } else {
                false
            }
        };
        let res = self
            .ranges
            .of_defined_bounded(r, &mut self.data_defs, &stop, &admit);
        self.mem.reserved = self.mem.reserved.saturating_add(added.get());
        self.mem.used = self.mem.used.saturating_add(added.get());
        match res {
            Ok(rid) => Ok(Some(rid)),
            Err(Fail::Unsupported(_)) => Ok(None),
            Err(Fail::Memory) => {
                super::admit(false, s.limits)?;
                Ok(None)
            }
            Err(Fail::Stopped) => {
                poll(s.limits)?;
                Ok(None)
            }
        }
    }

    fn data_literal(&mut self, lit: &Literal, s: &Scratch<'_>) -> Result<Option<Rid>, Error> {
        let added = Cell::new(0usize);
        let admit = |bytes: usize| {
            if s.meter.grow(bytes) {
                added.set(added.get().saturating_add(bytes));
                true
            } else {
                false
            }
        };
        let res = self.ranges.literal_bounded(lit, &admit);
        self.mem.reserved = self.mem.reserved.saturating_add(added.get());
        self.mem.used = self.mem.used.saturating_add(added.get());
        match res {
            Ok(rid) => Ok(Some(rid)),
            Err(Fail::Unsupported(_)) => Ok(None),
            Err(Fail::Memory) => {
                super::admit(false, s.limits)?;
                Ok(None)
            }
            Err(Fail::Stopped) => {
                poll(s.limits)?;
                Ok(None)
            }
        }
    }

    fn data_not(&mut self, rid: Rid, s: &Scratch<'_>) -> Result<Option<Rid>, Error> {
        let added = Cell::new(0usize);
        let admit = |bytes: usize| {
            if s.meter.grow(bytes) {
                added.set(added.get().saturating_add(bytes));
                true
            } else {
                false
            }
        };
        let res = self.ranges.not_bounded(rid, &admit);
        self.mem.reserved = self.mem.reserved.saturating_add(added.get());
        self.mem.used = self.mem.used.saturating_add(added.get());
        match res {
            Ok(rid) => Ok(Some(rid)),
            Err(Fail::Unsupported(_)) => Ok(None),
            Err(Fail::Memory) => {
                super::admit(false, s.limits)?;
                Ok(None)
            }
            Err(Fail::Stopped) => {
                poll(s.limits)?;
                Ok(None)
            }
        }
    }

    fn least(&mut self, n: u32, r: u32, c: u32, s: &Scratch<'_>) -> Result<u32, Error> {
        if n == 0 {
            return Ok(TOP);
        }
        if c == BOT {
            return Ok(BOT);
        }
        self.intern(Con::Least(n, r, c), s)
    }

    fn most(&mut self, n: u32, r: u32, c: u32, s: &Scratch<'_>) -> Result<u32, Error> {
        if c == BOT {
            return Ok(TOP);
        }
        if n == 0 {
            let not = self.not(c, s)?;
            return self.all(r, not, s);
        }
        let at = self.intern(Con::Most(n, r, c), s)?;
        let not = self.not(c, s)?;
        self.quals[c as usize] = true;
        self.quals[not as usize] = true;
        Ok(at)
    }

    /// The negation of a concept in negation normal form.
    fn not(&mut self, c: u32, s: &Scratch<'_>) -> Result<u32, Error> {
        let known = self.neg[c as usize];
        if known != u32::MAX {
            return Ok(known);
        }
        let not = match self.cons[c as usize].clone() {
            Con::Top => BOT,
            Con::Bot => TOP,
            Con::Atom(a) => self.intern(Con::Not(a), s)?,
            Con::Not(a) => self.intern(Con::Atom(a), s)?,
            Con::And(cs) => {
                let mut parts = Vec::with_capacity(cs.len());
                for &d in cs.iter() {
                    parts.push(self.not(d, s)?);
                }
                self.or(parts, s)?
            }
            Con::Or(cs) => {
                let mut parts = Vec::with_capacity(cs.len());
                for &d in cs.iter() {
                    parts.push(self.not(d, s)?);
                }
                self.and(parts, s)?
            }
            Con::All(r, d) => {
                let not = self.not(d, s)?;
                self.least(1, r, not, s)?
            }
            Con::AllNfa(..) => return Ok(TOP),
            Con::Least(1, r, d) => {
                let not = self.not(d, s)?;
                self.all(r, not, s)?
            }
            Con::Least(n, r, d) => self.most(n - 1, r, d, s)?,
            Con::Most(n, r, d) => self.least(n + 1, r, d, s)?,
            Con::SelfRole(r) => self.intern(Con::NotSelfRole(r), s)?,
            Con::NotSelfRole(r) => self.intern(Con::SelfRole(r), s)?,
            Con::Data(a) => {
                let atom = self.data_atoms[a as usize];
                match atom.negate() {
                    Some(neg) => self.data_con(neg, s)?,
                    None => BOT,
                }
            }
        };
        self.neg[c as usize] = not;
        self.neg[not as usize] = c;
        Ok(not)
    }

    fn role(&self, p: &ObjectPropertyExpression) -> Option<u32> {
        let at = *self.properties.get(p.named())?;
        Some(match p {
            ObjectPropertyExpression::Property(_) => 2 * at,
            ObjectPropertyExpression::InverseOf(_) => 2 * at + 1,
        })
    }

    /// Whether a role is simple: no transitive property or property chain is at or below it.
    fn simple(&self, r: u32) -> bool {
        !self.non_simple[r as usize]
    }

    /// The concept of a class expression, or `None` for one outside the fragment and
    /// past the bound on nodes.
    fn concept(&mut self, e: &C, left: &mut usize, s: &Scratch<'_>) -> Result<Option<u32>, Error> {
        let Some(rest) = left.checked_sub(1) else {
            return Ok(None);
        };
        *left = rest;
        let filler = |kb: &mut Self, f: &Option<Box<C>>, left: &mut usize| match f {
            Some(f) => kb.concept(f, left, s),
            None => Ok(Some(TOP)),
        };
        Ok(Some(match e {
            C::Class(k) if k.as_str() == crate::vocab::OWL_THING => TOP,
            C::Class(k) if k.as_str() == crate::vocab::OWL_NOTHING => BOT,
            C::Class(k) => {
                let Some(&a) = self.atom_of.get(k) else {
                    return Ok(None);
                };
                self.intern(Con::Atom(a), s)?
            }
            C::ObjectIntersectionOf(cs) => {
                let mut parts = Vec::with_capacity(cs.len());
                for c in cs {
                    let Some(c) = self.concept(c, left, s)? else {
                        return Ok(None);
                    };
                    parts.push(c);
                }
                self.and(parts, s)?
            }
            C::ObjectUnionOf(cs) => {
                let mut parts = Vec::with_capacity(cs.len());
                for c in cs {
                    let Some(c) = self.concept(c, left, s)? else {
                        return Ok(None);
                    };
                    parts.push(c);
                }
                self.or(parts, s)?
            }
            C::ObjectComplementOf(c) => {
                let Some(c) = self.concept(c, left, s)? else {
                    return Ok(None);
                };
                self.not(c, s)?
            }
            C::ObjectSomeValuesFrom(p, f) => {
                let (Some(r), Some(f)) = (self.role(p), self.concept(f, left, s)?) else {
                    return Ok(None);
                };
                self.least(1, r, f, s)?
            }
            C::ObjectAllValuesFrom(p, f) => {
                let (Some(r), Some(f)) = (self.role(p), self.concept(f, left, s)?) else {
                    return Ok(None);
                };
                self.all(r, f, s)?
            }
            C::ObjectMinCardinality(n, p, f) => {
                let (Some(r), Some(f)) = (self.role(p), filler(self, f, left)?) else {
                    return Ok(None);
                };
                if *n > LEAST || (*n >= 2 && !self.simple(r)) {
                    return Ok(None);
                }
                self.least(*n, r, f, s)?
            }
            C::ObjectMaxCardinality(n, p, f) => {
                let (Some(r), Some(f)) = (self.role(p), filler(self, f, left)?) else {
                    return Ok(None);
                };
                if *n >= LEAST || (*n >= 1 && !self.simple(r)) {
                    return Ok(None);
                }
                self.most(*n, r, f, s)?
            }
            C::ObjectExactCardinality(n, p, f) => {
                let (Some(r), Some(f)) = (self.role(p), filler(self, f, left)?) else {
                    return Ok(None);
                };
                if *n >= LEAST || (*n >= 1 && !self.simple(r)) {
                    return Ok(None);
                }
                let least = self.least(*n, r, f, s)?;
                let most = self.most(*n, r, f, s)?;
                self.and(vec![least, most], s)?
            }
            C::ObjectHasSelf(p) => {
                let Some(r) = self.role(p) else {
                    return Ok(None);
                };
                if !self.simple(r) {
                    return Ok(None);
                }
                self.intern(Con::SelfRole(r), s)?
            }
            C::DataSomeValuesFrom(ps, r) => {
                if ps.len() != 1 {
                    return Ok(None);
                }
                let Some(&d) = self.data_properties.get(&ps[0]) else {
                    return Ok(None);
                };
                let Some(rid) = self.data_range(r, s)? else {
                    return Ok(None);
                };
                self.data_con(DataAtom::AtLeast(d, 1, rid), s)?
            }
            C::DataAllValuesFrom(ps, r) => {
                if ps.len() != 1 {
                    return Ok(None);
                }
                let Some(&d) = self.data_properties.get(&ps[0]) else {
                    return Ok(None);
                };
                let Some(rid) = self.data_range(r, s)? else {
                    return Ok(None);
                };
                let Some(not_rid) = self.data_not(rid, s)? else {
                    return Ok(None);
                };
                self.data_con(DataAtom::AtMost(d, 0, not_rid), s)?
            }
            C::DataHasValue(p, lit) => {
                let Some(&d) = self.data_properties.get(p) else {
                    return Ok(None);
                };
                let Some(rid) = self.data_literal(lit, s)? else {
                    return Ok(None);
                };
                self.data_con(DataAtom::AtLeast(d, 1, rid), s)?
            }
            C::DataMinCardinality(n, p, r) => {
                let Some(&d) = self.data_properties.get(p) else {
                    return Ok(None);
                };
                let rid = match r {
                    Some(r) => match self.data_range(r, s)? {
                        Some(rid) => rid,
                        None => return Ok(None),
                    },
                    None => Ranges::FULL,
                };
                self.data_con(DataAtom::AtLeast(d, *n as u64, rid), s)?
            }
            C::DataMaxCardinality(n, p, r) => {
                let Some(&d) = self.data_properties.get(p) else {
                    return Ok(None);
                };
                let rid = match r {
                    Some(r) => match self.data_range(r, s)? {
                        Some(rid) => rid,
                        None => return Ok(None),
                    },
                    None => Ranges::FULL,
                };
                self.data_con(DataAtom::AtMost(d, *n as u64, rid), s)?
            }
            C::DataExactCardinality(n, p, r) => {
                let Some(&d) = self.data_properties.get(p) else {
                    return Ok(None);
                };
                let rid = match r {
                    Some(r) => match self.data_range(r, s)? {
                        Some(rid) => rid,
                        None => return Ok(None),
                    },
                    None => Ranges::FULL,
                };
                let least = self.data_con(DataAtom::AtLeast(d, *n as u64, rid), s)?;
                let most = self.data_con(DataAtom::AtMost(d, *n as u64, rid), s)?;
                self.and(vec![least, most], s)?
            }
            _ => return Ok(None),
        }))
    }

    /// Reads the disjunction of `parts`, which holds at every element, in the cheapest
    /// way that is equivalent to it. `budget` bounds the disjunctions of one axiom.
    fn clause(
        &mut self,
        parts: Vec<u32>,
        budget: &mut usize,
        s: &Scratch<'_>,
    ) -> Result<Option<()>, Error> {
        let Some(rest) = budget.checked_sub(1) else {
            return Ok(None);
        };
        *budget = rest;
        let whole = self.or(parts, s)?;
        let parts: Vec<u32> = match &self.cons[whole as usize] {
            Con::Top => return Ok(Some(())),
            Con::Or(cs) => cs.to_vec(),
            _ => vec![whole],
        };
        // a negated class unfolds the rest from the class
        if let Some(at) = parts
            .iter()
            .position(|&c| matches!(self.cons[c as usize], Con::Not(_)))
        {
            let Con::Not(a) = self.cons[parts[at] as usize] else {
                return Ok(None);
            };
            let mut others = parts;
            others.remove(at);
            let rest = self.or(others, s)?;
            self.mem.need(3 * size_of::<u32>(), s)?;
            self.unfold[a as usize].push(rest);
            return Ok(Some(()));
        }
        // a conjunction among the disjuncts gives a disjunction for each conjunct
        if let Some(at) = parts
            .iter()
            .position(|&c| matches!(self.cons[c as usize], Con::And(_)))
        {
            let Con::And(conjuncts) = self.cons[parts[at] as usize].clone() else {
                return Ok(None);
            };
            // only where a conjunct lets the disjunction unfold from a class
            let helps = conjuncts.iter().any(|&c| self.unfolds(c));
            if helps {
                let mut others = parts.clone();
                others.remove(at);
                for &c in conjuncts.iter() {
                    let mut with = others.clone();
                    with.push(c);
                    if self.clause(with, budget, s)?.is_none() {
                        return Ok(None);
                    }
                }
                return Ok(Some(()));
            }
        }
        // `∀R.¬X ⊔ rest` is `X ⊑ ∀R⁻.rest`, which unfolds from a class of `X`, and
        // `∀R.⊥ ⊔ rest` gives `rest` to every element with a successor over `R`
        if let Some(at) = parts.iter().position(|&c| match self.cons[c as usize] {
            Con::All(_, f) => f == BOT || self.unfolds(f),
            _ => false,
        }) {
            let Con::All(r, f) = self.cons[parts[at] as usize] else {
                return Ok(None);
            };
            let mut others = parts;
            others.remove(at);
            let rest = self.or(others, s)?;
            if f == BOT {
                if self.reflexive[r as usize] {
                    // every element has a self-loop over `r`, so `∀r.⊥` never holds
                    return self.clause(vec![rest], budget, s);
                }
                if self.has_chain[r as usize] {
                    // `∃r.⊤ ⊑ rest` is `⊤ ⊑ ∀r⁻.rest`, which propagates across chains
                    let back = self.all(inv(r), rest, s)?;
                    self.mem.need(3 * size_of::<u32>(), s)?;
                    self.global.push(back);
                    return Ok(Some(()));
                }
                self.mem.need(3 * size_of::<u32>(), s)?;
                self.range[inv(r) as usize].push(rest);
                return Ok(Some(()));
            }
            let back = self.all(inv(r), rest, s)?;
            return self.clause(vec![f, back], budget, s);
        }
        self.mem.need(3 * size_of::<u32>(), s)?;
        self.global.push(whole);
        Ok(Some(()))
    }

    /// Whether a disjunction with `c` among its disjuncts unfolds from a named class.
    fn unfolds(&self, c: u32) -> bool {
        match &self.cons[c as usize] {
            Con::Not(_) => true,
            Con::Or(cs) => cs
                .iter()
                .any(|&d| matches!(self.cons[d as usize], Con::Not(_))),
            _ => false,
        }
    }

    fn include(&mut self, l: &C, r: &C, s: &Scratch<'_>) -> Result<Option<()>, Error> {
        let mut left = EXPR_NODES;
        let (Some(l), Some(r)) = (
            self.concept(l, &mut left, s)?,
            self.concept(r, &mut left, s)?,
        ) else {
            return Ok(None);
        };
        if !s.spend(1 + EXPR_NODES - left)? {
            return Ok(None);
        }
        let not = self.not(l, s)?;
        let mut budget = READINGS;
        self.clause(vec![not, r], &mut budget, s)
    }

    /// Reads a module, or `None` when an axiom is outside the fragment and past the
    /// call's bounds.
    fn read(module: &[&K], s: &Scratch<'_>) -> Result<Option<Self>, Error> {
        let mut kb = Kb {
            cons: vec![Con::Top, Con::Bot],
            index: HashMap::new(),
            neg: vec![BOT, TOP],
            quals: vec![false, false],
            atoms: Vec::new(),
            atom_of: HashMap::new(),
            properties: HashMap::new(),
            sup: Vec::new(),
            transitive: Vec::new(),
            non_simple: Vec::new(),
            has_chain: Vec::new(),
            reflexive: Vec::new(),
            asymmetric: Vec::new(),
            disjoint_roles: Vec::new(),
            trans_sub: Vec::new(),
            nfa_start: Vec::new(),
            nfa_accept: Vec::new(),
            nfa_trans: Vec::new(),
            range: Vec::new(),
            unfold: Vec::new(),
            global: Vec::new(),
            data_properties: HashMap::new(),
            data_props: Vec::new(),
            data_disjoint: Vec::new(),
            data_functional: Vec::new(),
            data_adj: Vec::new(),
            ranges: Ranges::new(),
            data_defs: Defs::new(FxHashMap::default()),
            data_atoms: Vec::new(),
            data_atom_of: HashMap::new(),
            data_cache: HashMap::new(),
            mem: Reserve {
                used: 0,
                reserved: 0,
            },
        };
        kb.index.insert(Con::Top, TOP);
        kb.index.insert(Con::Bot, BOT);
        let read = kb.fill(module, s);
        match read {
            Ok(Some(())) => Ok(Some(kb)),
            Ok(None) => {
                kb.mem.free(s);
                Ok(None)
            }
            Err(e) => {
                kb.mem.free(s);
                Err(e)
            }
        }
    }

    fn fill(&mut self, module: &[&K], s: &Scratch<'_>) -> Result<Option<()>, Error> {
        // the names and datatype definitions
        let mut supported = true;
        let mut def_map: FxHashMap<Datatype, Arc<DataRange>> = FxHashMap::default();
        let is_top_sub = |ax: &K| {
            matches!(
                ax,
                K::SubObjectPropertyOf(_, sup)
                    if sup.named().as_str() == crate::vocab::OWL_TOP_OBJECT_PROPERTY
            ) || matches!(
                ax,
                K::Declaration(Entity::ObjectProperty(p))
                    if p.as_str() == crate::vocab::OWL_TOP_OBJECT_PROPERTY
            )
        };
        for &ax in module {
            if !s.spend(1)? {
                return Ok(None);
            }
            if is_top_sub(ax) {
                continue;
            }
            if let K::DatatypeDefinition(dt, range) = ax {
                self.mem
                    .need(size_of::<Datatype>() + size_of::<Arc<DataRange>>() + 64, s)?;
                def_map.insert(dt.clone(), Arc::new(range.clone()));
            }
            let mut failed = None;
            visit_axiom_entities(ax, &mut |e| {
                match e {
                    EntityRef::Class(c) => {
                        if !matches!(
                            c.as_str(),
                            crate::vocab::OWL_THING | crate::vocab::OWL_NOTHING
                        ) && !self.atom_of.contains_key(c)
                        {
                            if let Err(e) = self
                                .mem
                                .need(4 * (size_of::<Class>() + size_of::<Vec<u32>>() + 16), s)
                            {
                                failed.get_or_insert(e);
                            }
                            self.atom_of.insert(c.clone(), self.atoms.len() as u32);
                            self.atoms.push(c.clone());
                        }
                    }
                    EntityRef::ObjectProperty(p) => {
                        if matches!(
                            p.as_str(),
                            crate::vocab::OWL_TOP_OBJECT_PROPERTY
                                | crate::vocab::OWL_BOTTOM_OBJECT_PROPERTY
                        ) {
                            supported = false;
                        } else if !self.properties.contains_key(p) {
                            if let Err(e) = self.mem.need(
                                4 * size_of::<ObjectProperty>() + 16 * size_of::<Vec<u32>>(),
                                s,
                            ) {
                                failed.get_or_insert(e);
                            }
                            let at = self.properties.len() as u32;
                            self.properties.insert(p.clone(), at);
                        }
                    }
                    EntityRef::DataProperty(p) => {
                        if matches!(
                            p.as_str(),
                            crate::vocab::OWL_TOP_DATA_PROPERTY
                                | crate::vocab::OWL_BOTTOM_DATA_PROPERTY
                        ) {
                            supported = false;
                        } else if !self.data_properties.contains_key(p) {
                            if let Err(e) = self
                                .mem
                                .need(4 * size_of::<DataProperty>() + 8 * size_of::<DataProp>(), s)
                            {
                                failed.get_or_insert(e);
                            }
                            let at = self.data_properties.len();
                            self.data_properties.insert(p.clone(), at);
                        }
                    }
                    EntityRef::NamedIndividual(_) | EntityRef::AnonymousIndividual => {
                        supported = false
                    }
                    _ => {}
                }
                Ok::<(), Error>(())
            })?;
            if let Some(e) = failed {
                return Err(e);
            }
            if !supported {
                return Ok(None);
            }
        }
        self.data_defs = Defs::new(def_map);
        let roles = 2 * self.properties.len();
        if roles >= u32::MAX as usize / 2 {
            return Ok(None);
        }
        let dprops = self.data_properties.len();
        self.unfold = vec![Vec::new(); self.atoms.len()];
        self.range = vec![Vec::new(); roles];
        self.transitive = vec![false; roles];
        self.reflexive = vec![false; roles];
        self.asymmetric = vec![false; roles];
        self.data_props = vec![DataProp::default(); dprops];
        self.data_functional = vec![false; dprops];
        // the hierarchy of the properties, as the edges from each to the ones above it
        let mut above: Vec<Vec<u32>> = vec![Vec::new(); roles];
        let mut edges = 0usize;
        let mut functional: Vec<u32> = Vec::new();
        let mut irreflexive: Vec<u32> = Vec::new();
        let mut asymmetric_in: Vec<u32> = Vec::new();
        let mut disjoint_pairs: Vec<(u32, u32)> = Vec::new();
        let mut chains: Vec<(Vec<u32>, u32)> = Vec::new();
        for &ax in module {
            if !s.spend(1)? {
                return Ok(None);
            }
            if is_top_sub(ax) {
                continue;
            }
            let mut edge = |kb: &mut Self,
                            sub: &ObjectPropertyExpression,
                            sup: &ObjectPropertyExpression|
             -> Result<Option<()>, Error> {
                let (Some(a), Some(b)) = (kb.role(sub), kb.role(sup)) else {
                    return Ok(None);
                };
                kb.mem.need(6 * size_of::<u32>(), s)?;
                above[a as usize].push(b);
                above[inv(a) as usize].push(inv(b));
                edges += 2;
                Ok(Some(()))
            };
            let taken = match ax {
                K::Declaration(_)
                | K::DatatypeDefinition(..)
                | K::SubClassOf(..)
                | K::EquivalentClasses(_)
                | K::DisjointClasses(_)
                | K::DisjointUnion(..)
                | K::ObjectPropertyDomain(..)
                | K::ObjectPropertyRange(..)
                | K::DataPropertyDomain(..) => Some(()),
                K::SubObjectPropertyOf(SubObjectPropertyExpression::Expression(sub), sup) => {
                    edge(self, sub, sup)?
                }
                K::SubObjectPropertyOf(SubObjectPropertyExpression::Chain(chain), sup) => {
                    if chain.is_empty() {
                        None
                    } else if chain.len() == 1 {
                        edge(self, &chain[0], sup)?
                    } else {
                        let Some(r) = self.role(sup) else {
                            return Ok(None);
                        };
                        let mut seq = Vec::with_capacity(chain.len());
                        for p in chain {
                            let Some(w) = self.role(p) else {
                                return Ok(None);
                            };
                            seq.push(w);
                        }
                        let rev: Vec<u32> = seq.iter().rev().map(|&w| inv(w)).collect();
                        self.mem.need(4 * seq.len() * size_of::<u32>(), s)?;
                        chains.push((seq, r));
                        chains.push((rev, inv(r)));
                        Some(())
                    }
                }
                K::EquivalentObjectProperties(ps) => {
                    let mut taken = Some(());
                    let mut prev = ps.iter().next_back();
                    for p in ps {
                        if let Some(prev) = prev
                            && edge(self, prev, p)?.is_none()
                        {
                            taken = None;
                        }
                        prev = Some(p);
                    }
                    taken
                }
                K::InverseObjectProperties(p, q) => {
                    let q = q.inverse();
                    match edge(self, p, &q)? {
                        Some(()) => edge(self, &q, p)?,
                        None => None,
                    }
                }
                K::SymmetricObjectProperty(p) => edge(self, p, &p.inverse())?,
                K::TransitiveObjectProperty(p) => match self.role(p) {
                    Some(r) => {
                        self.transitive[r as usize] = true;
                        self.transitive[inv(r) as usize] = true;
                        Some(())
                    }
                    None => None,
                },
                K::ReflexiveObjectProperty(p) => match self.role(p) {
                    Some(r) => {
                        self.reflexive[r as usize] = true;
                        self.reflexive[inv(r) as usize] = true;
                        Some(())
                    }
                    None => None,
                },
                K::IrreflexiveObjectProperty(p) => match self.role(p) {
                    Some(r) => {
                        irreflexive.push(r);
                        Some(())
                    }
                    None => None,
                },
                K::AsymmetricObjectProperty(p) => match self.role(p) {
                    Some(r) => {
                        asymmetric_in.push(r);
                        Some(())
                    }
                    None => None,
                },
                K::DisjointObjectProperties(ps) => {
                    if ps.len() > PAIRS {
                        None
                    } else {
                        let mut rs = Vec::with_capacity(ps.len());
                        for p in ps.iter() {
                            let Some(r) = self.role(p) else {
                                return Ok(None);
                            };
                            rs.push(r);
                        }
                        for (i, &a) in rs.iter().enumerate() {
                            for &b in &rs[i + 1..] {
                                self.mem.need(4 * size_of::<u32>(), s)?;
                                disjoint_pairs.push((a, b));
                            }
                        }
                        Some(())
                    }
                }
                K::FunctionalObjectProperty(p) => match self.role(p) {
                    Some(r) => {
                        functional.push(r);
                        Some(())
                    }
                    None => None,
                },
                K::InverseFunctionalObjectProperty(p) => match self.role(p) {
                    Some(r) => {
                        functional.push(inv(r));
                        Some(())
                    }
                    None => None,
                },
                K::SubDataPropertyOf(sub, sup) => {
                    match (self.data_properties.get(sub), self.data_properties.get(sup)) {
                        (Some(&a), Some(&b)) => {
                            self.mem.need(2 * size_of::<usize>(), s)?;
                            self.data_props[a].supers.push(b);
                            Some(())
                        }
                        _ => None,
                    }
                }
                K::EquivalentDataProperties(ps) => {
                    let mut ids = Vec::with_capacity(ps.len());
                    for p in ps {
                        let Some(&id) = self.data_properties.get(p) else {
                            return Ok(None);
                        };
                        ids.push(id);
                    }
                    if ids.len() >= 2 {
                        let mut prev = *ids.last().unwrap();
                        for id in ids {
                            self.mem.need(2 * size_of::<usize>(), s)?;
                            self.data_props[prev].supers.push(id);
                            prev = id;
                        }
                    }
                    Some(())
                }
                K::DisjointDataProperties(ps) => {
                    if ps.len() > PAIRS {
                        None
                    } else {
                        let mut ids = Vec::with_capacity(ps.len());
                        for p in ps.iter() {
                            let Some(&id) = self.data_properties.get(p) else {
                                return Ok(None);
                            };
                            ids.push(id);
                        }
                        for (i, &a) in ids.iter().enumerate() {
                            for &b in &ids[i + 1..] {
                                self.mem.need(2 * size_of::<(usize, usize)>(), s)?;
                                self.data_disjoint.push((a, b));
                            }
                        }
                        Some(())
                    }
                }
                K::FunctionalDataProperty(p) => match self.data_properties.get(p) {
                    Some(&d) => {
                        self.data_functional[d] = true;
                        Some(())
                    }
                    None => None,
                },
                K::DataPropertyRange(p, r) => match self.data_properties.get(p).copied() {
                    Some(d) => match self.data_range(r, s)? {
                        Some(rid) => {
                            self.mem.need(2 * size_of::<Rid>(), s)?;
                            self.data_props[d].ranges.push(rid);
                            Some(())
                        }
                        None => None,
                    },
                    None => None,
                },
                _ => None,
            };
            if taken.is_none() {
                return Ok(None);
            }
        }
        // undirected adjacency over data properties for slicing local problems
        if dprops > 0 {
            let mut adj = vec![Vec::new(); dprops];
            for (d, prop) in self.data_props.iter_mut().enumerate() {
                prop.supers.sort_unstable();
                prop.supers.dedup();
                prop.ranges.sort_unstable();
                prop.ranges.dedup();
                for &u in &prop.supers {
                    if u != d {
                        adj[d].push(u);
                        adj[u].push(d);
                    }
                }
            }
            for &(a, b) in &self.data_disjoint {
                if a != b {
                    adj[a].push(b);
                    adj[b].push(a);
                }
            }
            for list in &mut adj {
                list.sort_unstable();
                list.dedup();
                self.mem.need(2 * list.len() * size_of::<usize>(), s)?;
            }
            self.data_adj = adj.into_iter().map(Vec::into_boxed_slice).collect();
        }
        // the properties above each property
        if !s.spend(roles.saturating_add(edges))? {
            return Ok(None);
        }
        let mut seen = vec![u32::MAX; roles];
        let mut stack: Vec<u32> = Vec::new();
        self.mem
            .need(roles * (size_of::<u32>() + 2 * size_of::<Box<[u32]>>()), s)?;
        for r in 0..roles as u32 {
            let mut found = vec![r];
            seen[r as usize] = r;
            stack.push(r);
            while let Some(x) = stack.pop() {
                if !s.spend(1 + above[x as usize].len())? {
                    return Ok(None);
                }
                for &y in &above[x as usize] {
                    if seen[y as usize] != r {
                        seen[y as usize] = r;
                        found.push(y);
                        stack.push(y);
                    }
                }
            }
            found.sort_unstable();
            self.mem.need(2 * found.len() * size_of::<u32>(), s)?;
            self.sup.push(found.into());
        }
        // close reflexivity upward along the property hierarchy
        let base_refl = self.reflexive.clone();
        for (r, &is_refl) in base_refl.iter().enumerate() {
            if !is_refl {
                continue;
            }
            for &up in self.sup[r].iter() {
                self.reflexive[up as usize] = true;
                self.reflexive[inv(up) as usize] = true;
            }
        }
        // check regularity of property chains and build NFAs for chained roles
        self.has_chain = vec![false; roles];
        self.nfa_start = vec![u32::MAX; roles];
        if !chains.is_empty() && self.build_nfas(&chains, s)?.is_none() {
            return Ok(None);
        }
        // non-simple roles: transitive or RHS of a chain, closed upward
        self.non_simple = vec![false; roles];
        for r in 0..roles {
            if self.transitive[r] || self.has_chain[r] {
                for &up in self.sup[r].iter() {
                    self.non_simple[up as usize] = true;
                }
            }
        }
        let mut below: Vec<Vec<u32>> = vec![Vec::new(); roles];
        for r in 0..roles as u32 {
            if !self.transitive[r as usize] {
                continue;
            }
            for &up in self.sup[r as usize].iter() {
                self.mem.need(3 * size_of::<u32>(), s)?;
                below[up as usize].push(r);
            }
        }
        self.trans_sub = below.into_iter().map(Vec::into_boxed_slice).collect();
        for r in functional {
            if !self.simple(r) {
                return Ok(None);
            }
            let most = self.most(1, r, TOP, s)?;
            self.mem.need(3 * size_of::<u32>(), s)?;
            self.global.push(most);
        }
        for r in irreflexive {
            if !self.simple(r) {
                return Ok(None);
            }
            let not_self = self.intern(Con::NotSelfRole(r), s)?;
            self.mem.need(3 * size_of::<u32>(), s)?;
            self.global.push(not_self);
        }
        for r in asymmetric_in {
            if !self.simple(r) {
                return Ok(None);
            }
            self.asymmetric[r as usize] = true;
            self.asymmetric[inv(r) as usize] = true;
            let not_self = self.intern(Con::NotSelfRole(r), s)?;
            self.mem.need(3 * size_of::<u32>(), s)?;
            self.global.push(not_self);
        }
        let mut disj_roles: Vec<Vec<u32>> = vec![Vec::new(); roles];
        for (a, b) in disjoint_pairs {
            if !self.simple(a) || !self.simple(b) {
                return Ok(None);
            }
            if self.reflexive[a as usize] && self.reflexive[b as usize] {
                // Every element has both self-loops, including elements for which
                // neither loop is stored as an explicit edge.
                self.mem.need(3 * size_of::<u32>(), s)?;
                self.global.push(BOT);
            } else if a == b {
                // a property disjoint with itself is empty
                let empty = self.all(a, BOT, s)?;
                let not_self = self.intern(Con::NotSelfRole(a), s)?;
                self.mem.need(6 * size_of::<u32>(), s)?;
                self.global.push(empty);
                self.global.push(not_self);
            } else {
                disj_roles[a as usize].push(b);
                disj_roles[b as usize].push(a);
                disj_roles[inv(a) as usize].push(inv(b));
                disj_roles[inv(b) as usize].push(inv(a));
            }
        }
        for list in &mut disj_roles {
            list.sort_unstable();
            list.dedup();
            self.mem.need(2 * list.len() * size_of::<u32>(), s)?;
        }
        self.disjoint_roles = disj_roles.into_iter().map(Vec::into_boxed_slice).collect();
        // the class axioms
        for &ax in module {
            if !s.spend(1)? {
                return Ok(None);
            }
            let taken = match ax {
                K::SubClassOf(l, r) => self.include(l, r, s)?,
                K::EquivalentClasses(cs) => {
                    let mut taken = Some(());
                    let mut prev = cs.iter().next_back();
                    for c in cs {
                        if let Some(prev) = prev
                            && self.include(prev, c, s)?.is_none()
                        {
                            taken = None;
                            break;
                        }
                        prev = Some(c);
                    }
                    taken
                }
                K::DisjointClasses(cs) => self.disjoint(cs.as_slice(), s)?,
                K::DisjointUnion(a, cs) => {
                    let a = C::Class(a.clone());
                    let union = C::ObjectUnionOf(cs.iter().cloned().collect());
                    let mut taken = self.include(&a, &union, s)?;
                    if taken.is_some() {
                        taken = self.include(&union, &a, s)?;
                    }
                    if taken.is_some() {
                        taken = self.disjoint(cs.as_slice(), s)?;
                    }
                    taken
                }
                K::ObjectPropertyDomain(p, c) => {
                    self.include(&C::ObjectSomeValuesFrom(p.clone(), Box::new(thing())), c, s)?
                }
                K::ObjectPropertyRange(p, c) => self.include(
                    &C::ObjectSomeValuesFrom(p.inverse(), Box::new(thing())),
                    c,
                    s,
                )?,
                K::DataPropertyDomain(p, c) => {
                    let Some(&d) = self.data_properties.get(p) else {
                        return Ok(None);
                    };
                    let mut left = EXPR_NODES;
                    let Some(c) = self.concept(c, &mut left, s)? else {
                        return Ok(None);
                    };
                    let none = self.data_con(DataAtom::AtMost(d, 0, Ranges::FULL), s)?;
                    let mut budget = READINGS;
                    self.clause(vec![none, c], &mut budget, s)?
                }
                _ => Some(()),
            };
            if taken.is_none() {
                return Ok(None);
            }
        }
        Ok(Some(()))
    }

    /// Checks OWL 2 DL regularity of `chains` and builds ε-free NFAs for every role that
    /// has a chain at or below it. Returns `Ok(None)` when the role hierarchy is not
    /// regular or the automata exceed [`MAX_NFA_STATES`].
    fn build_nfas(
        &mut self,
        chains: &[(Vec<u32>, u32)],
        s: &Scratch<'_>,
    ) -> Result<Option<()>, Error> {
        let roles = self.sup.len();
        let props = roles / 2;
        let dir_equiv = |sup: &[Box<[u32]>], a: u32, b: u32| -> bool {
            sup[a as usize].binary_search(&b).is_ok() && sup[b as usize].binary_search(&a).is_ok()
        };
        // Property-name equivalence classes (r and inv(r) share one rank).
        // Edge p -> q iff some orientation of p is below some orientation of q.
        let Some(p_reach_bytes) = props.checked_mul(props) else {
            return Ok(None);
        };
        self.mem.need(p_reach_bytes, s)?;
        let mut p_reach: Vec<bool> = vec![false; p_reach_bytes];
        for r in 0..roles {
            if !s.spend(1 + self.sup[r].len())? {
                return Ok(None);
            }
            let p = r / 2;
            for &u in self.sup[r].iter() {
                p_reach[p * props + u as usize / 2] = true;
            }
        }
        // Group property names into SCCs under p_reach
        let rank_of_bytes = props.saturating_mul(size_of::<usize>());
        self.mem.need(rank_of_bytes, s)?;
        let mut rank_of = vec![usize::MAX; props];
        let mut ranks = 0usize;
        for p in 0..props {
            if !s.spend(1)? {
                return Ok(None);
            }
            if rank_of[p] != usize::MAX {
                continue;
            }
            if !s.spend(props - p)? {
                return Ok(None);
            }
            for q in p..props {
                if p_reach[p * props + q] && p_reach[q * props + p] {
                    rank_of[q] = ranks;
                }
            }
            ranks += 1;
        }
        drop(p_reach);
        self.mem.release(p_reach_bytes, s);

        // Directed edges of the strict partial order `≺` on ranks
        let mut prec_bytes = ranks.saturating_mul(size_of::<Vec<usize>>());
        self.mem.need(prec_bytes, s)?;
        let mut prec: Vec<Vec<usize>> = vec![Vec::new(); ranks];
        for r in 0..roles {
            if !s.spend(1 + self.sup[r].len())? {
                return Ok(None);
            }
            let a = rank_of[r / 2];
            for &u in self.sup[r].iter() {
                let b = rank_of[u as usize / 2];
                if a != b {
                    let add = 2 * size_of::<usize>();
                    self.mem.need(add, s)?;
                    prec_bytes = prec_bytes.saturating_add(add);
                    prec[a].push(b);
                }
            }
        }
        // Validate every chain against the 4 regular forms
        let mut reg_chains_bytes = 0usize;
        let mut reg_chains: Vec<(usize, u8, Vec<u32>, u32)> = Vec::new();
        for (w, r) in chains {
            if !s.spend(1 + w.len())? {
                return Ok(None);
            }
            let r = *r;
            let rr = rank_of[r as usize / 2];
            if w.len() == 2 && dir_equiv(&self.sup, w[0], r) && dir_equiv(&self.sup, w[1], r) {
                self.transitive[r as usize] = true;
                self.transitive[inv(r) as usize] = true;
                continue;
            }
            let (kind, sub_slice): (u8, &[u32]) = if dir_equiv(&self.sup, w[0], r)
                && w[1..].iter().all(|&x| rank_of[x as usize / 2] != rr)
            {
                (1, &w[1..])
            } else if dir_equiv(&self.sup, *w.last().unwrap(), r)
                && w[..w.len() - 1]
                    .iter()
                    .all(|&x| rank_of[x as usize / 2] != rr)
            {
                (2, &w[..w.len() - 1])
            } else if w.iter().all(|&x| rank_of[x as usize / 2] != rr) {
                (0, w.as_slice())
            } else {
                return Ok(None);
            };
            let prec_add = sub_slice.len().saturating_mul(2 * size_of::<usize>());
            let chain_add = size_of::<(usize, u8, Vec<u32>, u32)>()
                .saturating_add(sub_slice.len().saturating_mul(size_of::<u32>()));
            self.mem.need(prec_add.saturating_add(chain_add), s)?;
            prec_bytes = prec_bytes.saturating_add(prec_add);
            reg_chains_bytes = reg_chains_bytes.saturating_add(chain_add);
            for &x in sub_slice {
                prec[rank_of[x as usize / 2]].push(rr);
            }
            reg_chains.push((rr, kind, sub_slice.to_vec(), r));
        }
        // Topological sort of ranks (Kahn's algorithm)
        let topo_tmp_bytes = 2 * ranks.saturating_mul(size_of::<usize>());
        let order_bytes = ranks.saturating_mul(size_of::<usize>());
        self.mem
            .need(topo_tmp_bytes.saturating_add(order_bytes), s)?;
        let mut indeg = vec![0usize; ranks];
        for list in &mut prec {
            if !s.spend(1 + list.len())? {
                return Ok(None);
            }
            list.sort_unstable();
            list.dedup();
            for &b in list.iter() {
                indeg[b] += 1;
            }
        }
        let mut order: Vec<usize> = Vec::with_capacity(ranks);
        let mut q: Vec<usize> = (0..ranks).filter(|&i| indeg[i] == 0).collect();
        while let Some(u) = q.pop() {
            if !s.spend(1 + prec[u].len())? {
                return Ok(None);
            }
            order.push(u);
            for &v in &prec[u] {
                indeg[v] -= 1;
                if indeg[v] == 0 {
                    q.push(v);
                }
            }
        }
        drop((prec, indeg, q));
        self.mem
            .release(prec_bytes.saturating_add(topo_tmp_bytes), s);
        if order.len() != ranks {
            return Ok(None);
        }
        // Mark `has_chain[r]` for any role that has a non-trivial chain at or below it
        for &(_, _, _, r) in &reg_chains {
            if !s.spend(1 + self.sup[r as usize].len())? {
                return Ok(None);
            }
            for &u in self.sup[r as usize].iter() {
                self.has_chain[u as usize] = true;
            }
        }
        // Mark non-simple roles (transitive or chained, closed upward) so that a chain
        // component with a transitive or chained sub-property also builds a sub-automaton.
        let needed_bytes = 2 * roles;
        let group_bytes = ranks
            .saturating_mul(2 * size_of::<Vec<u32>>())
            .saturating_add(roles.saturating_mul(size_of::<u32>()))
            .saturating_add(reg_chains.len().saturating_mul(size_of::<usize>()));
        self.mem.need(needed_bytes.saturating_add(group_bytes), s)?;
        let mut non_simple = vec![false; roles];
        for r in 0..roles {
            if !s.spend(1)? {
                return Ok(None);
            }
            if self.transitive[r] || self.has_chain[r] {
                if !s.spend(self.sup[r].len())? {
                    return Ok(None);
                }
                for &up in self.sup[r].iter() {
                    non_simple[up as usize] = true;
                }
            }
        }
        let mut roles_in_rank: Vec<Vec<u32>> = vec![Vec::new(); ranks];
        for r in 0..roles as u32 {
            roles_in_rank[rank_of[r as usize / 2]].push(r);
        }
        let mut chains_in_rank: Vec<Vec<usize>> = vec![Vec::new(); ranks];
        for (idx, &(rr, ..)) in reg_chains.iter().enumerate() {
            chains_in_rank[rr].push(idx);
        }
        // Collect roles that need an ε-NFA (chained roles + any non-simple role they depend on)
        let mut needed = self.has_chain.clone();
        for &rank in order.iter().rev() {
            if !s.spend(1 + roles_in_rank[rank].len())? {
                return Ok(None);
            }
            if !roles_in_rank[rank].iter().any(|&r| needed[r as usize]) {
                continue;
            }
            for &ci in &chains_in_rank[rank] {
                let &(_, _, ref sub, r) = &reg_chains[ci];
                if !s.spend(1 + sub.len())? {
                    return Ok(None);
                }
                if needed[r as usize] {
                    for &w in sub {
                        if non_simple[w as usize] {
                            needed[w as usize] = true;
                        }
                    }
                }
            }
            for sub in 0..roles {
                if !s.spend(1)? {
                    return Ok(None);
                }
                if non_simple[sub] {
                    if !s.spend(self.sup[sub].len())? {
                        return Ok(None);
                    }
                    for &u in self.sup[sub].iter() {
                        if rank_of[u as usize / 2] == rank && needed[u as usize] {
                            needed[sub] = true;
                        }
                    }
                }
            }
        }
        // Build ε-NFAs in topological order of ranks
        let sub_auto_bytes = roles.saturating_mul(size_of::<Option<(usize, usize)>>());
        self.mem.need(sub_auto_bytes, s)?;
        let mut build_tmp_bytes = rank_of_bytes
            .saturating_add(reg_chains_bytes)
            .saturating_add(order_bytes)
            .saturating_add(needed_bytes)
            .saturating_add(group_bytes)
            .saturating_add(sub_auto_bytes);
        let mut eps: Vec<Vec<usize>> = Vec::new();
        let mut trans: Vec<Vec<(u32, usize)>> = Vec::new();
        let mut sub_auto: Vec<Option<(usize, usize)>> = vec![None; roles];
        let new_state = |eps: &mut Vec<Vec<usize>>,
                         trans: &mut Vec<Vec<(u32, usize)>>,
                         mem: &mut Reserve,
                         tmp: &mut usize,
                         s: &Scratch<'_>|
         -> Result<Option<usize>, Error> {
            if eps.len() >= MAX_NFA_STATES {
                return Ok(None);
            }
            let add = 2 * (size_of::<Vec<usize>>() + size_of::<Vec<(u32, usize)>>());
            mem.need(add, s)?;
            *tmp = tmp.saturating_add(add);
            let id = eps.len();
            eps.push(Vec::new());
            trans.push(Vec::new());
            Ok(Some(id))
        };
        let copy_sub = |eps: &mut Vec<Vec<usize>>,
                        trans: &mut Vec<Vec<(u32, usize)>>,
                        lo: usize,
                        hi: usize,
                        from: usize,
                        to: usize,
                        mem: &mut Reserve,
                        tmp: &mut usize,
                        s: &Scratch<'_>|
         -> Result<Option<()>, Error> {
            let count = hi - lo;
            if eps.len() + count > MAX_NFA_STATES {
                return Ok(None);
            }
            let mut edges_e = 2usize;
            let mut edges_t = 0usize;
            for st in lo..hi {
                edges_e = edges_e.saturating_add(eps[st].len());
                edges_t = edges_t.saturating_add(trans[st].len());
            }
            if !s.spend(count.saturating_add(edges_e).saturating_add(edges_t))? {
                return Ok(None);
            }
            let add = count
                .saturating_mul(2 * (size_of::<Vec<usize>>() + size_of::<Vec<(u32, usize)>>()))
                .saturating_add(edges_e.saturating_mul(2 * size_of::<usize>()))
                .saturating_add(edges_t.saturating_mul(2 * size_of::<(u32, usize)>()));
            mem.need(add, s)?;
            *tmp = tmp.saturating_add(add);
            let base = eps.len();
            for st in lo..hi {
                let e: Vec<usize> = eps[st].iter().map(|&t| base + (t - lo)).collect();
                let t: Vec<(u32, usize)> = trans[st]
                    .iter()
                    .map(|&(r, dst)| (r, base + (dst - lo)))
                    .collect();
                eps.push(e);
                trans.push(t);
            }
            eps[from].push(base);
            eps[base + 1].push(to);
            Ok(Some(()))
        };
        // Group roles of each rank into directed SCCs
        let mut dir_sccs: Vec<Vec<u32>> = Vec::new();
        for &rank in &order {
            let in_rank = &roles_in_rank[rank];
            if !s.spend(1 + in_rank.len())? {
                return Ok(None);
            }
            let mut used = vec![false; in_rank.len()];
            for i in 0..in_rank.len() {
                if !s.spend(1)? {
                    return Ok(None);
                }
                if used[i] {
                    continue;
                }
                if !s.spend(in_rank.len() - i)? {
                    return Ok(None);
                }
                let mut d = Vec::new();
                for j in i..in_rank.len() {
                    if !used[j] && dir_equiv(&self.sup, in_rank[i], in_rank[j]) {
                        used[j] = true;
                        d.push(in_rank[j]);
                    }
                }
                if !d.iter().any(|&r| needed[r as usize]) {
                    continue;
                }
                let Some(s_d) =
                    new_state(&mut eps, &mut trans, &mut self.mem, &mut build_tmp_bytes, s)?
                else {
                    return Ok(None);
                };
                let Some(f_d) =
                    new_state(&mut eps, &mut trans, &mut self.mem, &mut build_tmp_bytes, s)?
                else {
                    return Ok(None);
                };
                let add = d
                    .len()
                    .saturating_mul(2 * size_of::<(u32, usize)>())
                    .saturating_add(2 * size_of::<usize>());
                self.mem.need(add, s)?;
                build_tmp_bytes = build_tmp_bytes.saturating_add(add);
                for &r in &d {
                    trans[s_d].push((r, f_d));
                }
                if d.iter().any(|&r| self.transitive[r as usize]) {
                    eps[f_d].push(s_d);
                }
                // Embed sub-automata of strict subroles (already built in earlier ranks)
                let rep = d[0];
                for sub in 0..roles as u32 {
                    if !s.spend(1)? {
                        return Ok(None);
                    }
                    if !d.contains(&sub)
                        && self.sup[sub as usize].binary_search(&rep).is_ok()
                        && let Some((lo, hi)) = sub_auto[sub as usize]
                        && copy_sub(
                            &mut eps,
                            &mut trans,
                            lo,
                            hi,
                            s_d,
                            f_d,
                            &mut self.mem,
                            &mut build_tmp_bytes,
                            s,
                        )?
                        .is_none()
                    {
                        return Ok(None);
                    }
                }
                // Embed chains whose RHS is in `d`
                for &ci in &chains_in_rank[rank] {
                    let &(_, kind, ref seq, r) = &reg_chains[ci];
                    if !s.spend(1)? {
                        return Ok(None);
                    }
                    if !d.contains(&r) {
                        continue;
                    }
                    let (start, end) = match kind {
                        1 => (f_d, f_d),
                        2 => (s_d, s_d),
                        _ => (s_d, f_d),
                    };
                    let mut cur = start;
                    for (idx, &w) in seq.iter().enumerate() {
                        if !s.spend(1)? {
                            return Ok(None);
                        }
                        let next = if idx + 1 == seq.len() {
                            end
                        } else {
                            let Some(st) = new_state(
                                &mut eps,
                                &mut trans,
                                &mut self.mem,
                                &mut build_tmp_bytes,
                                s,
                            )?
                            else {
                                return Ok(None);
                            };
                            st
                        };
                        if let Some((lo, hi)) = sub_auto[w as usize] {
                            if copy_sub(
                                &mut eps,
                                &mut trans,
                                lo,
                                hi,
                                cur,
                                next,
                                &mut self.mem,
                                &mut build_tmp_bytes,
                                s,
                            )?
                            .is_none()
                            {
                                return Ok(None);
                            }
                        } else {
                            let edge_add = 2 * size_of::<(u32, usize)>();
                            self.mem.need(edge_add, s)?;
                            build_tmp_bytes = build_tmp_bytes.saturating_add(edge_add);
                            trans[cur].push((w, next));
                        }
                        cur = next;
                    }
                }
                let hi = eps.len();
                for &r in &d {
                    sub_auto[r as usize] = Some((s_d, hi));
                }
                if d.iter().any(|&r| self.has_chain[r as usize]) {
                    let d_add = size_of::<Vec<u32>>().saturating_add(d.len() * size_of::<u32>());
                    self.mem.need(d_add, s)?;
                    build_tmp_bytes = build_tmp_bytes.saturating_add(d_add);
                    dir_sccs.push(d);
                }
            }
        }
        // ε-elimination for every directed SCC with `has_chain`
        for d in dir_sccs {
            let Some((lo, hi)) = sub_auto[d[0] as usize] else {
                continue;
            };
            let accept_state = lo + 1;
            let local_n = hi - lo;
            // ε-closure of each state in `lo..hi`
            let mut elim_bytes =
                local_n.saturating_mul(size_of::<Vec<usize>>() + 1 + size_of::<usize>());
            self.mem.need(elim_bytes, s)?;
            let mut closures: Vec<Vec<usize>> = vec![Vec::new(); local_n];
            for i in 0..local_n {
                if !s.spend(1)? {
                    return Ok(None);
                }
                let mut vis = vec![false; local_n];
                let mut st = vec![lo + i];
                vis[i] = true;
                let mut cl = Vec::new();
                while let Some(u) = st.pop() {
                    if !s.spend(1 + eps[u].len())? {
                        return Ok(None);
                    }
                    if cl.len() == cl.capacity() {
                        let grow = cl.capacity().max(4).saturating_mul(size_of::<usize>());
                        self.mem.need(grow, s)?;
                        elim_bytes = elim_bytes.saturating_add(grow);
                    }
                    cl.push(u);
                    for &v in &eps[u] {
                        if (lo..hi).contains(&v) && !vis[v - lo] {
                            vis[v - lo] = true;
                            st.push(v);
                        }
                    }
                }
                cl.sort_unstable();
                closures[i] = cl;
            }
            // BFS reachable states from `lo` (deduping identical ε-closures)
            let mut id_of: HashMap<Vec<usize>, u32> = HashMap::new();
            let mut work: Vec<(Vec<usize>, u32)> = Vec::new();
            let start_id = self.nfa_accept.len() as u32;
            if start_id as usize >= MAX_NFA_STATES {
                return Ok(None);
            }
            let start_entry = 2 * (size_of::<Vec<usize>>() + size_of::<u32>())
                + size_of::<(Vec<usize>, u32)>()
                + 2 * closures[0].len().saturating_mul(size_of::<usize>());
            self.mem.need(start_entry, s)?;
            elim_bytes = elim_bytes.saturating_add(start_entry);
            let start_cl = closures[0].clone();
            self.mem
                .need(size_of::<bool>() + 2 * size_of::<Box<[(u32, u32)]>>(), s)?;
            self.nfa_accept
                .push(start_cl.binary_search(&accept_state).is_ok());
            self.nfa_trans.push(Box::default());
            id_of.insert(start_cl.clone(), start_id);
            work.push((start_cl, start_id));
            let mut head = 0usize;
            while head < work.len() {
                if !s.spend(1)? {
                    return Ok(None);
                }
                let cl = std::mem::take(&mut work[head].0);
                let cur_id = work[head].1;
                head += 1;
                let mut out: Vec<(u32, u32)> = Vec::new();
                let mut out_tmp = 0usize;
                for &u in &cl {
                    if !s.spend(1 + trans[u].len())? {
                        return Ok(None);
                    }
                    for &(role, dst) in &trans[u] {
                        if !(lo..hi).contains(&dst) {
                            continue;
                        }
                        let dst_cl = &closures[dst - lo];
                        let dst_id = if let Some(&id) = id_of.get(dst_cl) {
                            id
                        } else {
                            let id = self.nfa_accept.len() as u32;
                            if id as usize >= MAX_NFA_STATES {
                                return Ok(None);
                            }
                            let entry_bytes = 2 * (size_of::<Vec<usize>>() + size_of::<u32>())
                                + size_of::<(Vec<usize>, u32)>()
                                + 2 * dst_cl.len().saturating_mul(size_of::<usize>());
                            self.mem.need(entry_bytes, s)?;
                            elim_bytes = elim_bytes.saturating_add(entry_bytes);
                            self.mem
                                .need(size_of::<bool>() + 2 * size_of::<Box<[(u32, u32)]>>(), s)?;
                            self.nfa_accept
                                .push(dst_cl.binary_search(&accept_state).is_ok());
                            self.nfa_trans.push(Box::default());
                            id_of.insert(dst_cl.clone(), id);
                            work.push((dst_cl.clone(), id));
                            id
                        };
                        if out.len() == out.capacity() {
                            let grow = out
                                .capacity()
                                .max(4)
                                .saturating_mul(size_of::<(u32, u32)>());
                            self.mem.need(grow, s)?;
                            out_tmp = out_tmp.saturating_add(grow);
                        }
                        out.push((role, dst_id));
                    }
                }
                out.sort_unstable();
                out.dedup();
                self.mem.need(2 * out.len() * size_of::<(u32, u32)>(), s)?;
                self.nfa_trans[cur_id as usize] = out.into();
                self.mem.release(out_tmp, s);
            }
            drop((closures, id_of, work));
            self.mem.release(elim_bytes, s);
            for r in d {
                self.nfa_start[r as usize] = start_id;
            }
        }
        drop((
            eps,
            trans,
            sub_auto,
            roles_in_rank,
            chains_in_rank,
            rank_of,
            reg_chains,
            order,
            non_simple,
            needed,
        ));
        self.mem.release(build_tmp_bytes, s);
        Ok(Some(()))
    }

    fn disjoint(&mut self, cs: &[C], s: &Scratch<'_>) -> Result<Option<()>, Error> {
        if cs.len() > PAIRS {
            return Ok(None);
        }
        for (i, a) in cs.iter().enumerate() {
            for b in &cs[i + 1..] {
                let both = C::ObjectIntersectionOf([a.clone(), b.clone()].into_iter().collect());
                // one expression twice is disjoint with itself, so it is empty
                let both = if a == b { a.clone() } else { both };
                if self.include(&both, &nothing(), s)?.is_none() {
                    return Ok(None);
                }
            }
        }
        Ok(Some(()))
    }
}

/// What a test holds, reserved from the caller's meter before it grows.
struct Ledger {
    /// the bytes of the nodes that are alive, which each node adds and takes away
    nodes: Rc<Cell<usize>>,
    /// the bytes of the queues, the saved states, the choices and the dependency sets
    other: usize,
    reserved: usize,
}

impl Ledger {
    fn new() -> Self {
        Ledger {
            nodes: Rc::new(Cell::new(0)),
            other: 0,
            reserved: 0,
        }
    }

    /// Makes room for `bytes` more.
    fn room(&mut self, bytes: usize, s: &Scratch<'_>) -> Result<(), Error> {
        let need = self
            .nodes
            .get()
            .saturating_add(self.other)
            .saturating_add(bytes);
        if need > self.reserved {
            let more = (need - self.reserved).max(CHUNK).max(self.reserved / 4);
            s.grow(more)?;
            self.reserved += more;
        }
        Ok(())
    }

    /// Reserves `bytes` that [`Ledger::give`] gives back.
    fn take(&mut self, bytes: usize, s: &Scratch<'_>) -> Result<(), Error> {
        self.room(bytes, s)?;
        self.other += bytes;
        Ok(())
    }

    fn give(&mut self, bytes: usize) {
        self.other = self.other.saturating_sub(bytes);
    }

    fn free(&mut self, s: &Scratch<'_>) {
        s.meter.free(self.reserved);
        self.reserved = 0;
    }
}

/// The dependency sets of one test: each a sorted list of the choices it depends on.
struct Deps {
    sets: Vec<Box<[u32]>>,
    index: HashMap<Box<[u32]>, u32>,
    unions: HashMap<(u32, u32), u32>,
}

impl Deps {
    fn new() -> Self {
        let mut index = HashMap::new();
        index.insert(Box::default(), 0);
        Deps {
            sets: vec![Box::default()],
            index,
            unions: HashMap::new(),
        }
    }

    fn intern(&mut self, set: Vec<u32>, mem: &mut Ledger, s: &Scratch<'_>) -> Result<u32, Error> {
        if let Some(&at) = self.index.get(set.as_slice()) {
            return Ok(at);
        }
        mem.take(
            2 * set.len() * size_of::<u32>() + size_of::<[usize; 8]>(),
            s,
        )?;
        let at = self.sets.len() as u32;
        let set: Box<[u32]> = set.into();
        self.sets.push(set.clone());
        self.index.insert(set, at);
        Ok(at)
    }

    fn union(&mut self, a: u32, b: u32, mem: &mut Ledger, s: &Scratch<'_>) -> Result<u32, Error> {
        if a == b || b == 0 {
            return Ok(a);
        }
        if a == 0 {
            return Ok(b);
        }
        let key = (a.min(b), a.max(b));
        if let Some(&at) = self.unions.get(&key) {
            return Ok(at);
        }
        let (x, y) = (&self.sets[a as usize], &self.sets[b as usize]);
        let mut out = Vec::with_capacity(x.len() + y.len());
        let (mut i, mut j) = (0, 0);
        while i < x.len() || j < y.len() {
            let next = match (x.get(i), y.get(j)) {
                (Some(&p), Some(&q)) if p == q => {
                    i += 1;
                    j += 1;
                    p
                }
                (Some(&p), Some(&q)) if p < q => {
                    i += 1;
                    p
                }
                (Some(_), Some(&q)) => {
                    j += 1;
                    q
                }
                (Some(&p), None) => {
                    i += 1;
                    p
                }
                (None, Some(&q)) => {
                    j += 1;
                    q
                }
                (None, None) => break,
            };
            out.push(next);
        }
        let at = self.intern(out, mem, s)?;
        mem.take(6 * size_of::<u32>(), s)?;
        self.unions.insert(key, at);
        Ok(at)
    }

    fn with(
        &mut self,
        a: u32,
        level: u32,
        mem: &mut Ledger,
        s: &Scratch<'_>,
    ) -> Result<u32, Error> {
        let one = self.intern(vec![level], mem, s)?;
        self.union(a, one, mem, s)
    }

    fn without(
        &mut self,
        a: u32,
        level: u32,
        mem: &mut Ledger,
        s: &Scratch<'_>,
    ) -> Result<u32, Error> {
        let set: Vec<u32> = self.sets[a as usize]
            .iter()
            .copied()
            .filter(|&l| l != level)
            .collect();
        self.intern(set, mem, s)
    }

    fn latest(&self, a: u32) -> Option<u32> {
        self.sets[a as usize].last().copied()
    }
}

/// A node of a completion tree. A saved state shares its nodes with the states after
/// it, and a node is copied when a later state changes it.
struct Node {
    /// the parent, or `u32::MAX` at the root
    parent: u32,
    /// the properties of the edge from the parent with their dependencies, sorted
    up: Vec<(u32, u32)>,
    /// explicit self-loop properties on this node (beyond `kb.reflexive`), sorted
    self_roles: Vec<(u32, u32)>,
    /// the concepts with their dependencies, sorted
    label: Vec<(u32, u32)>,
    children: Vec<u32>,
    /// the nodes that this node differs from
    distinct: Vec<(u32, u32)>,
    /// whether a merge removed the node
    pruned: bool,
    /// the sum of the hashes of the label's concepts
    sig: u64,
    /// what the node holds, as the bytes reserved for it
    bytes: usize,
    /// the bytes of the nodes that are alive
    live: Rc<Cell<usize>>,
}

impl Clone for Node {
    fn clone(&self) -> Self {
        self.live.set(self.live.get() + self.bytes);
        Node {
            parent: self.parent,
            up: self.up.clone(),
            self_roles: self.self_roles.clone(),
            label: self.label.clone(),
            children: self.children.clone(),
            distinct: self.distinct.clone(),
            pruned: self.pruned,
            sig: self.sig,
            bytes: self.bytes,
            live: self.live.clone(),
        }
    }
}

impl Drop for Node {
    fn drop(&mut self) {
        self.live.set(self.live.get().saturating_sub(self.bytes));
    }
}

fn mix(c: u32) -> u64 {
    let x = (c as u64 + 1).wrapping_mul(0x9E37_79B9_7F4A_7C15);
    x ^ (x >> 29)
}

#[derive(Clone, Default)]
struct State {
    nodes: Vec<Rc<Node>>,
    /// the concepts whose rule has not run
    agenda: Vec<(u32, u32)>,
    /// the nodes whose data restrictions are checked again
    data_dirty: Vec<u32>,
    /// the disjunctions that no disjunct was chosen for
    ors: Vec<(u32, u32)>,
    /// the nodes whose at-most restrictions are read again
    dirty: Vec<u32>,
    /// the at-least restrictions that may lack a successor, in the order they came
    leasts: Vec<(u32, u32)>,
}

impl State {
    /// The bytes of the list of nodes and the queues, by `size` of each buffer.
    fn held(&self, size: fn(usize, usize) -> usize) -> usize {
        size(self.nodes.len(), self.nodes.capacity()) * size_of::<Rc<Node>>()
            + (size(self.agenda.len(), self.agenda.capacity())
                + size(self.ors.len(), self.ors.capacity())
                + size(self.leasts.len(), self.leasts.capacity()))
                * size_of::<(u32, u32)>()
            + (size(self.dirty.len(), self.dirty.capacity())
                + size(self.data_dirty.len(), self.data_dirty.capacity()))
                * size_of::<u32>()
    }

    /// What the state in hand holds: the buffers as they are.
    fn live(&self) -> usize {
        self.held(|_, capacity| capacity)
    }

    /// What a copy of the state holds: buffers of the lengths.
    fn copy(&self) -> usize {
        self.held(|len, _| len)
    }
}

#[derive(Clone, Copy)]
enum Alt {
    /// a concept for a node
    Add(u32, u32),
    /// the second node, a child of the first, merged into the third
    Merge(u32, u32, u32),
}

struct Choice {
    saved: State,
    alts: Vec<Alt>,
    next: usize,
    /// the dependencies of the choice itself
    base: u32,
    /// the dependencies of the clashes of the alternatives tried
    failed: u32,
    /// the bytes reserved for the choice and its saved state
    bytes: usize,
}

/// The bytes reserved for one entry of a sorted list or a queue, whose buffer has up
/// to twice its length and moves when it grows.
const ENTRY: usize = 3 * size_of::<(u32, u32)>();

struct Search<'k, 's, 'a> {
    kb: &'k mut Kb,
    s: &'s Scratch<'a>,
    st: State,
    deps: Deps,
    stack: Vec<Choice>,
    mem: Ledger,
    work: &'k mut usize,
}

impl Search<'_, '_, '_> {
    fn tick(&mut self) -> Result<(), Stop> {
        if *self.work == 0 {
            return Err(Stop::Over);
        }
        *self.work -= 1;
        if (*self.work).is_multiple_of(RANGE_POLL_STEP) {
            poll(self.s.limits)?;
        }
        Ok(())
    }

    /// Makes room for one more entry of a buffer of the state with `len` of `capacity`
    /// entries of `size` bytes. A full buffer doubles, and the old one is held while it
    /// moves. The value is the capacity to grow to.
    fn queue(&mut self, len: usize, capacity: usize, size: usize) -> Result<usize, Stop> {
        if len < capacity {
            return Ok(capacity);
        }
        let grown = (2 * capacity).max(4);
        self.mem.room(grown * size, self.s)?;
        self.mem.other += (grown - capacity) * size;
        Ok(grown)
    }

    fn push_agenda(&mut self, x: u32, c: u32) -> Result<(), Stop> {
        let (len, capacity) = (self.st.agenda.len(), self.st.agenda.capacity());
        let grown = self.queue(len, capacity, size_of::<(u32, u32)>())?;
        self.st.agenda.reserve_exact(grown - len);
        self.st.agenda.push((x, c));
        Ok(())
    }

    fn push_or(&mut self, x: u32, c: u32) -> Result<(), Stop> {
        let (len, capacity) = (self.st.ors.len(), self.st.ors.capacity());
        let grown = self.queue(len, capacity, size_of::<(u32, u32)>())?;
        self.st.ors.reserve_exact(grown - len);
        self.st.ors.push((x, c));
        Ok(())
    }

    fn push_least(&mut self, x: u32, c: u32) -> Result<(), Stop> {
        let (len, capacity) = (self.st.leasts.len(), self.st.leasts.capacity());
        let grown = self.queue(len, capacity, size_of::<(u32, u32)>())?;
        self.st.leasts.reserve_exact(grown - len);
        self.st.leasts.push((x, c));
        Ok(())
    }

    fn push_dirty(&mut self, x: u32) -> Result<(), Stop> {
        let (len, capacity) = (self.st.dirty.len(), self.st.dirty.capacity());
        let grown = self.queue(len, capacity, size_of::<u32>())?;
        self.st.dirty.reserve_exact(grown - len);
        self.st.dirty.push(x);
        Ok(())
    }

    fn push_data_dirty(&mut self, x: u32) -> Result<(), Stop> {
        let (len, capacity) = (self.st.data_dirty.len(), self.st.data_dirty.capacity());
        let grown = self.queue(len, capacity, size_of::<u32>())?;
        self.st.data_dirty.reserve_exact(grown - len);
        self.st.data_dirty.push(x);
        Ok(())
    }

    /// The node to change, with `more` bytes reserved for it. A node that a saved state
    /// shares is copied first.
    fn change(&mut self, x: u32, more: usize) -> Result<&mut Node, Stop> {
        let node = &self.st.nodes[x as usize];
        let copy = if Rc::strong_count(node) > 1 {
            node.bytes
        } else {
            0
        };
        self.mem.room(copy + more, self.s)?;
        let node = Rc::make_mut(&mut self.st.nodes[x as usize]);
        node.bytes += more;
        node.live.set(node.live.get() + more);
        Ok(node)
    }

    fn union(&mut self, a: u32, b: u32) -> Result<u32, Stop> {
        Ok(self.deps.union(a, b, &mut self.mem, self.s)?)
    }

    fn dep_of(&self, x: u32, c: u32) -> Option<u32> {
        let label = &self.st.nodes[x as usize].label;
        label
            .binary_search_by_key(&c, |e| e.0)
            .ok()
            .map(|at| label[at].1)
    }

    fn has(&self, x: u32, c: u32) -> bool {
        c == TOP || self.dep_of(x, c).is_some()
    }

    fn edge_dep(&self, y: u32, r: u32) -> Option<u32> {
        let up = &self.st.nodes[y as usize].up;
        up.binary_search_by_key(&r, |e| e.0).ok().map(|at| up[at].1)
    }

    fn self_dep(&self, x: u32, r: u32) -> Option<u32> {
        if self.kb.reflexive[r as usize] {
            return Some(0);
        }
        let sr = &self.st.nodes[x as usize].self_roles;
        sr.binary_search_by_key(&r, |e| e.0).ok().map(|at| sr[at].1)
    }

    /// The neighbours of `x` over `r` with the dependencies of their edges.
    fn neighbours(&self, x: u32, r: u32) -> Vec<(u32, u32)> {
        let node = &self.st.nodes[x as usize];
        let mut out = Vec::new();
        if let Some(d) = self.self_dep(x, r) {
            out.push((x, d));
        }
        if node.parent != u32::MAX
            && let Some(d) = self.edge_dep(x, inv(r))
        {
            out.push((node.parent, d));
        }
        for &y in &node.children {
            if let Some(d) = self.edge_dep(y, r) {
                out.push((y, d));
            }
        }
        out
    }

    fn differ(&self, a: u32, b: u32) -> Option<u32> {
        self.st.nodes[a as usize]
            .distinct
            .iter()
            .find(|e| e.0 == b)
            .map(|e| e.1)
    }

    fn add(&mut self, x: u32, c: u32, dep: u32) -> Result<(), Stop> {
        if c == TOP {
            return Ok(());
        }
        if c == BOT {
            return Err(Stop::Clash(dep));
        }
        self.tick()?;
        let at = match self.st.nodes[x as usize]
            .label
            .binary_search_by_key(&c, |e| e.0)
        {
            Ok(_) => return Ok(()),
            Err(at) => at,
        };
        if !matches!(self.kb.cons[c as usize], Con::AllNfa(..)) {
            let not = self.kb.not(c, self.s)?;
            if let Some(other) = self.dep_of(x, not) {
                return Err(Stop::Clash(self.union(dep, other)?));
            }
        }
        if let Con::NotSelfRole(r) = self.kb.cons[c as usize]
            && let Some(other) = self.self_dep(x, r)
        {
            return Err(Stop::Clash(self.union(dep, other)?));
        }
        let node = self.change(x, ENTRY)?;
        node.label.insert(at, (c, dep));
        node.sig = node.sig.wrapping_add(mix(c));
        self.push_agenda(x, c)?;
        if self.kb.quals[c as usize] {
            self.push_dirty(x)?;
            let parent = self.st.nodes[x as usize].parent;
            if parent != u32::MAX {
                self.push_dirty(parent)?;
            }
            for at in 0..self.st.nodes[x as usize].children.len() {
                let child = self.st.nodes[x as usize].children[at];
                self.push_dirty(child)?;
            }
        }
        Ok(())
    }

    /// Adds a self-loop over `r` (and its superroles and inverses) on node `x`.
    fn add_self(&mut self, x: u32, r: u32, dep: u32) -> Result<(), Stop> {
        let mut new: Vec<u32> = Vec::new();
        for base in [r, inv(r)] {
            for at in 0..self.kb.sup[base as usize].len() {
                let t = self.kb.sup[base as usize][at];
                if self.kb.reflexive[t as usize] {
                    continue;
                }
                if let Err(pos) = self.st.nodes[x as usize]
                    .self_roles
                    .binary_search_by_key(&t, |e| e.0)
                {
                    self.change(x, ENTRY)?.self_roles.insert(pos, (t, dep));
                    new.push(t);
                }
            }
        }
        if new.is_empty() {
            return Ok(());
        }
        self.tick()?;
        // Check clashes against `¬∃t.Self` and disjoint object properties on `x`
        for &t in &new {
            let not_self = self.kb.intern(Con::NotSelfRole(t), self.s)?;
            if let Some(other) = self.dep_of(x, not_self) {
                return Err(Stop::Clash(self.union(dep, other)?));
            }
            for at in 0..self.kb.disjoint_roles[t as usize].len() {
                let u = self.kb.disjoint_roles[t as usize][at];
                if let Some(other) = self.self_dep(x, u) {
                    return Err(Stop::Clash(self.union(dep, other)?));
                }
            }
            for at in 0..self.kb.range[t as usize].len() {
                let c = self.kb.range[t as usize][at];
                self.add(x, c, dep)?;
            }
            for at in 0..self.kb.range[inv(t) as usize].len() {
                let c = self.kb.range[inv(t) as usize][at];
                self.add(x, c, dep)?;
            }
        }
        let label = self.st.nodes[x as usize].label.clone();
        for (c, d) in label {
            match self.kb.cons[c as usize] {
                Con::All(r2, f) if self.kb.nfa_start[r2 as usize] == u32::MAX => {
                    if new.contains(&r2) {
                        let d = self.union(d, dep)?;
                        self.add(x, f, d)?;
                    }
                    for at in 0..self.kb.trans_sub[r2 as usize].len() {
                        let t = self.kb.trans_sub[r2 as usize][at];
                        if new.contains(&t) {
                            let next = self.kb.all(t, f, self.s)?;
                            let d = self.union(d, dep)?;
                            self.add(x, next, d)?;
                        }
                    }
                }
                Con::AllNfa(q, f) => {
                    let count = self.kb.nfa_trans[q as usize].len();
                    for at in 0..count {
                        let (s, q2) = self.kb.nfa_trans[q as usize][at];
                        if new.contains(&s) {
                            let next = self.kb.all_nfa(q2, f, self.s)?;
                            let d = self.union(d, dep)?;
                            self.add(x, next, d)?;
                        }
                    }
                }
                _ => {}
            }
        }
        self.push_dirty(x)?;
        Ok(())
    }

    /// Checks whether the data restrictions in `x`'s label can hold together.
    fn check_data(&mut self, x: u32) -> Result<(), Stop> {
        let mut atoms: Vec<(u32, u32)> = Vec::new();
        let mut has_at_least = false;
        for &(c, d) in &self.st.nodes[x as usize].label {
            if let Con::Data(a) = self.kb.cons[c as usize] {
                if matches!(self.kb.data_atoms[a as usize], DataAtom::AtLeast(..)) {
                    has_at_least = true;
                }
                atoms.push((a, d));
            }
        }
        if !has_at_least {
            return Ok(());
        }
        self.tick()?;
        let mut key: Vec<u32> = atoms.iter().map(|&(a, _)| a).collect();
        key.sort_unstable();
        key.dedup();
        if let Some(&sat) = self.kb.data_cache.get(key.as_slice()) {
            if !sat {
                let mut dep = 0;
                for &(_, d) in &atoms {
                    dep = self.union(dep, d)?;
                }
                return Err(Stop::Clash(dep));
            }
            return Ok(());
        }
        // Slice to the connected components of data properties with an AtLeast atom
        let nprops = self.kb.data_props.len();
        let mut in_comp = vec![false; nprops];
        let mut stack = Vec::new();
        for &(a, _) in &atoms {
            if let DataAtom::AtLeast(d, ..) = self.kb.data_atoms[a as usize]
                && !in_comp[d]
            {
                in_comp[d] = true;
                stack.push(d);
            }
        }
        while let Some(u) = stack.pop() {
            for &v in self.kb.data_adj[u].iter() {
                if !in_comp[v] {
                    in_comp[v] = true;
                    stack.push(v);
                }
            }
        }
        let mut local_of = vec![usize::MAX; nprops];
        let mut orig: Vec<usize> = Vec::new();
        for d in 0..nprops {
            if in_comp[d] {
                local_of[d] = orig.len();
                orig.push(d);
            }
        }
        let mut prob = DataProblem {
            props: Vec::with_capacity(orig.len()),
            disjoint: Vec::new(),
            atoms: Vec::new(),
        };
        for &d in &orig {
            let supers = self.kb.data_props[d]
                .supers
                .iter()
                .filter_map(|&u| (local_of[u] != usize::MAX).then_some(local_of[u]))
                .collect();
            prob.props.push(DataProp {
                supers,
                ranges: self.kb.data_props[d].ranges.clone(),
            });
            if self.kb.data_functional[d] {
                prob.atoms
                    .push(DataAtom::AtMost(local_of[d], 1, Ranges::FULL));
            }
        }
        for &(a, b) in &self.kb.data_disjoint {
            if local_of[a] != usize::MAX && local_of[b] != usize::MAX {
                prob.disjoint.push((local_of[a], local_of[b]));
            }
        }
        for &a in &key {
            let atom = self.kb.data_atoms[a as usize];
            let d = data_atom_prop(atom);
            if local_of[d] != usize::MAX {
                prob.atoms.push(data_atom_with_prop(atom, local_of[d]));
            }
        }
        let ranges_added = Cell::new(0usize);
        let temp_held = Cell::new(0usize);
        let stop = || poll(self.s.limits).is_err();
        let admit_ranges = |bytes: usize| {
            if self.s.meter.grow(bytes) {
                ranges_added.set(ranges_added.get().saturating_add(bytes));
                true
            } else {
                false
            }
        };
        let mem_cb = |delta: isize| {
            if delta >= 0 {
                let b = delta as usize;
                if self.s.meter.grow(b) {
                    temp_held.set(temp_held.get().saturating_add(b));
                    true
                } else {
                    false
                }
            } else {
                let b = delta.unsigned_abs();
                let give = b.min(temp_held.get());
                self.s.meter.free(give);
                temp_held.set(temp_held.get() - give);
                true
            }
        };
        let ans = check_data_bounded(
            &mut self.kb.ranges,
            &prob,
            &DataBounds::default(),
            &stop,
            &admit_ranges,
            &mem_cb,
        );
        self.s.meter.free(temp_held.get());
        self.kb.mem.reserved = self.kb.mem.reserved.saturating_add(ranges_added.get());
        self.kb.mem.used = self.kb.mem.used.saturating_add(ranges_added.get());
        poll(self.s.limits)?;
        let sat = match ans {
            DataAnswer::Sat => true,
            DataAnswer::Unsat => false,
            DataAnswer::Unknown(_) => return Err(Stop::Over),
        };
        if self.kb.data_cache.len() < MAX_DATA_CACHE {
            let bytes = key.len() * size_of::<u32>() + size_of::<[usize; 8]>();
            self.kb.mem.need(bytes, self.s)?;
            self.kb.data_cache.insert(key.into_boxed_slice(), sat);
        }
        if !sat {
            let mut dep = 0;
            for &(a, d) in &atoms {
                if local_of[data_atom_prop(self.kb.data_atoms[a as usize])] != usize::MAX {
                    dep = self.union(dep, d)?;
                }
            }
            return Err(Stop::Clash(dep));
        }
        Ok(())
    }

    /// Runs the rule of a concept that is not a choice and makes no node.
    fn expand(&mut self, x: u32, c: u32) -> Result<(), Stop> {
        let Some(dep) = self.dep_of(x, c) else {
            return Ok(());
        };
        match self.kb.cons[c as usize].clone() {
            Con::Atom(a) => {
                for at in 0..self.kb.unfold[a as usize].len() {
                    let u = self.kb.unfold[a as usize][at];
                    self.add(x, u, dep)?;
                }
            }
            Con::And(cs) => {
                for &d in cs.iter() {
                    self.add(x, d, dep)?;
                }
            }
            Con::Or(_) => {
                self.push_or(x, c)?;
            }
            Con::All(r, f) => {
                let start = self.kb.nfa_start[r as usize];
                if start != u32::MAX {
                    let next = self.kb.all_nfa(start, f, self.s)?;
                    self.add(x, next, dep)?;
                } else {
                    for (y, e) in self.neighbours(x, r) {
                        let d = self.union(dep, e)?;
                        self.add(y, f, d)?;
                    }
                    for at in 0..self.kb.trans_sub[r as usize].len() {
                        let t = self.kb.trans_sub[r as usize][at];
                        let next = self.kb.all(t, f, self.s)?;
                        for (y, e) in self.neighbours(x, t) {
                            let d = self.union(dep, e)?;
                            self.add(y, next, d)?;
                        }
                    }
                }
            }
            Con::AllNfa(q, f) => {
                if self.kb.nfa_accept[q as usize] {
                    self.add(x, f, dep)?;
                }
                let count = self.kb.nfa_trans[q as usize].len();
                for at in 0..count {
                    let (s, q2) = self.kb.nfa_trans[q as usize][at];
                    let next = self.kb.all_nfa(q2, f, self.s)?;
                    for (y, e) in self.neighbours(x, s) {
                        let d = self.union(dep, e)?;
                        self.add(y, next, d)?;
                    }
                }
            }
            Con::SelfRole(r) => {
                self.add_self(x, r, dep)?;
            }
            Con::Data(_) => {
                self.push_data_dirty(x)?;
            }
            Con::Least(..) => {
                self.push_least(x, c)?;
            }
            Con::Most(..) => {
                self.push_dirty(x)?;
            }
            Con::Top | Con::Bot | Con::Not(_) | Con::NotSelfRole(_) => {}
        }
        Ok(())
    }

    /// Adds `r` and the properties above it to the edge from the parent of `y`.
    fn link(&mut self, y: u32, r: u32, dep: u32) -> Result<(), Stop> {
        let parent = self.st.nodes[y as usize].parent;
        let mut new: Vec<u32> = Vec::new();
        for at in 0..self.kb.sup[r as usize].len() {
            let t = self.kb.sup[r as usize][at];
            if let Err(pos) = self.st.nodes[y as usize]
                .up
                .binary_search_by_key(&t, |e| e.0)
            {
                self.change(y, ENTRY)?.up.insert(pos, (t, dep));
                new.push(t);
            }
        }
        if new.is_empty() {
            return Ok(());
        }
        self.tick()?;
        for &t in &new {
            if self.kb.asymmetric[t as usize]
                && let Some(other) = self.edge_dep(y, inv(t))
            {
                return Err(Stop::Clash(self.union(dep, other)?));
            }
            for at in 0..self.kb.disjoint_roles[t as usize].len() {
                let u = self.kb.disjoint_roles[t as usize][at];
                if let Some(other) = self.edge_dep(y, u) {
                    return Err(Stop::Clash(self.union(dep, other)?));
                }
            }
            for at in 0..self.kb.range[t as usize].len() {
                let c = self.kb.range[t as usize][at];
                self.add(y, c, dep)?;
            }
            for at in 0..self.kb.range[inv(t) as usize].len() {
                let c = self.kb.range[inv(t) as usize][at];
                self.add(parent, c, dep)?;
            }
        }
        // the universal restrictions of both ends over the new properties
        for (from, to, flip) in [(parent, y, false), (y, parent, true)] {
            let over = |t: u32| if flip { inv(t) } else { t };
            let label = self.st.nodes[from as usize].label.clone();
            for (c, d) in label {
                match self.kb.cons[c as usize] {
                    Con::All(r2, f) if self.kb.nfa_start[r2 as usize] == u32::MAX => {
                        if new.contains(&over(r2)) {
                            let d = self.union(d, dep)?;
                            self.add(to, f, d)?;
                        }
                        for at in 0..self.kb.trans_sub[r2 as usize].len() {
                            let t = self.kb.trans_sub[r2 as usize][at];
                            if new.contains(&over(t)) {
                                let next = self.kb.all(t, f, self.s)?;
                                let d = self.union(d, dep)?;
                                self.add(to, next, d)?;
                            }
                        }
                    }
                    Con::AllNfa(q, f) => {
                        let count = self.kb.nfa_trans[q as usize].len();
                        for at in 0..count {
                            let (s, q2) = self.kb.nfa_trans[q as usize][at];
                            if new.contains(&over(s)) {
                                let next = self.kb.all_nfa(q2, f, self.s)?;
                                let d = self.union(d, dep)?;
                                self.add(to, next, d)?;
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
        self.push_dirty(parent)?;
        self.push_dirty(y)?;
        Ok(())
    }

    fn node(&mut self, parent: u32) -> Result<u32, Stop> {
        if self.st.nodes.len() >= NODES {
            return Err(Stop::Over);
        }
        self.tick()?;
        let bytes = 2 * size_of::<Node>();
        self.mem.room(bytes, self.s)?;
        let (len, capacity) = (self.st.nodes.len(), self.st.nodes.capacity());
        let grown = self.queue(len, capacity, size_of::<Rc<Node>>())?;
        self.st.nodes.reserve_exact(grown - len);
        let y = self.st.nodes.len() as u32;
        self.mem.nodes.set(self.mem.nodes.get() + bytes);
        self.st.nodes.push(Rc::new(Node {
            parent,
            up: Vec::new(),
            self_roles: Vec::new(),
            label: Vec::new(),
            children: Vec::new(),
            distinct: Vec::new(),
            pruned: false,
            sig: 0,
            bytes,
            live: self.mem.nodes.clone(),
        }));
        if parent != u32::MAX {
            self.change(parent, ENTRY)?.children.push(y);
        }
        for at in 0..self.kb.global.len() {
            let g = self.kb.global[at];
            self.add(y, g, 0)?;
        }
        Ok(y)
    }

    fn set_distinct(&mut self, a: u32, b: u32, dep: u32) -> Result<(), Stop> {
        if a == b {
            return Err(Stop::Clash(dep));
        }
        if self.differ(a, b).is_some() {
            return Ok(());
        }
        self.change(a, ENTRY)?.distinct.push((b, dep));
        self.change(b, ENTRY)?.distinct.push((a, dep));
        Ok(())
    }

    /// Merges `y`, a child of `x`, into `z`, another child of `x`, `x` itself or `x`'s parent.
    fn merge(&mut self, x: u32, y: u32, z: u32, dep: u32) -> Result<(), Stop> {
        self.tick()?;
        let label = self.st.nodes[y as usize].label.clone();
        let up = self.st.nodes[y as usize].up.clone();
        let self_roles = self.st.nodes[y as usize].self_roles.clone();
        let distinct = self.st.nodes[y as usize].distinct.clone();
        // the node and what is below it leave the tree
        let mut stack = vec![y];
        while let Some(n) = stack.pop() {
            self.tick()?;
            let node = self.change(n, 0)?;
            node.pruned = true;
            stack.extend_from_slice(&node.children);
        }
        self.change(x, 0)?.children.retain(|&c| c != y);
        for (u, d) in distinct {
            let d = self.union(d, dep)?;
            if u == z {
                return Err(Stop::Clash(d));
            }
            if !self.st.nodes[u as usize].pruned {
                self.set_distinct(u, z, d)?;
            }
        }
        for (c, d) in label {
            let d = self.union(d, dep)?;
            self.add(z, c, d)?;
        }
        for (r, d) in self_roles {
            let d = self.union(d, dep)?;
            self.add_self(z, r, d)?;
        }
        let to_self = x == z;
        let to_parent = self.st.nodes[x as usize].parent == z;
        for (r, d) in up {
            let d = self.union(d, dep)?;
            if to_self {
                self.add_self(x, r, d)?;
            } else if to_parent {
                self.link(x, inv(r), d)?;
            } else {
                self.link(z, r, d)?;
            }
        }
        self.push_dirty(x)?;
        self.push_dirty(z)?;
        Ok(())
    }

    fn apply(&mut self, alt: Alt, dep: u32) -> Result<(), Stop> {
        match alt {
            Alt::Add(x, c) => self.add(x, c, dep),
            Alt::Merge(x, y, z) => self.merge(x, y, z, dep),
        }
    }

    /// Takes the first of `alts` and keeps the others for a clash that depends on it.
    fn choose(&mut self, alts: Vec<Alt>, base: u32) -> Result<(), Stop> {
        self.tick()?;
        let Some(&first) = alts.first() else {
            return Err(Stop::Clash(base));
        };
        if alts.len() == 1 {
            return self.apply(first, base);
        }
        // the saved state holds a list of its nodes and its queues, and shares the nodes
        let bytes = self.st.copy() + alts.len() * size_of::<Alt>() + 2 * size_of::<Choice>();
        self.mem.take(bytes, self.s)?;
        self.stack.push(Choice {
            saved: self.st.clone(),
            alts,
            next: 1,
            base,
            failed: 0,
            bytes,
        });
        let level = self.stack.len() as u32;
        let dep = self.deps.with(base, level, &mut self.mem, self.s)?;
        self.apply(first, dep)
    }

    /// Returns to the latest choice that a clash depends on and takes its next
    /// alternative. `false` when the clash depends on no choice.
    fn retreat(&mut self, mut clash: u32) -> Result<bool, Stop> {
        loop {
            self.tick()?;
            let Some(level) = self.deps.latest(clash) else {
                return Ok(false);
            };
            while self.stack.len() > level as usize {
                if let Some(dropped) = self.stack.pop() {
                    self.mem.give(dropped.bytes);
                }
            }
            let rest = self.deps.without(clash, level, &mut self.mem, self.s)?;
            let Some(choice) = self.stack.last_mut() else {
                return Ok(false);
            };
            let failed = self
                .deps
                .union(choice.failed, rest, &mut self.mem, self.s)?;
            choice.failed = failed;
            let alt = choice.alts[choice.next];
            choice.next += 1;
            let base = choice.base;
            let last = choice.next == choice.alts.len();
            // the state in hand is dropped, and its nodes give their bytes back
            self.mem.give(self.st.live());
            let dep = if last {
                // nothing is left to return to, so the alternative depends on what
                // made the choice and on what refuted the others
                let Some(choice) = self.stack.pop() else {
                    return Ok(false);
                };
                // the buffers of the saved state become those of the state in hand
                self.mem.give(choice.bytes);
                self.st = choice.saved;
                self.mem.take(self.st.live(), self.s)?;
                self.union(base, failed)?
            } else {
                let held = choice.saved.copy();
                self.st = State::default();
                self.mem.take(held, self.s)?;
                let Some(choice) = self.stack.last() else {
                    return Ok(false);
                };
                self.st = choice.saved.clone();
                self.deps.with(base, level, &mut self.mem, self.s)?
            };
            match self.apply(alt, dep) {
                Ok(()) => return Ok(true),
                Err(Stop::Clash(next)) => clash = next,
                Err(e) => return Err(e),
            }
        }
    }

    /// Reads the at-most restrictions of `x`. `true` when a rule ran.
    fn most(&mut self, x: u32) -> Result<bool, Stop> {
        let label = self.st.nodes[x as usize].label.clone();
        for (c, d0) in label {
            let Con::Most(n, r, q) = self.kb.cons[c as usize] else {
                continue;
            };
            self.tick()?;
            let around = self.neighbours(x, r);
            if q != TOP {
                let not = self.kb.not(q, self.s)?;
                for &(y, e) in &around {
                    if !self.has(y, q) && !self.has(y, not) {
                        let base = self.union(d0, e)?;
                        self.push_dirty(x)?;
                        self.choose(vec![Alt::Add(y, not), Alt::Add(y, q)], base)?;
                        return Ok(true);
                    }
                }
            }
            let mut counted: Vec<u32> = Vec::new();
            let mut base = d0;
            for &(y, e) in &around {
                let d = if q == TOP { Some(0) } else { self.dep_of(y, q) };
                if let Some(d) = d {
                    counted.push(y);
                    base = self.union(base, e)?;
                    base = self.union(base, d)?;
                }
            }
            if counted.len() <= n as usize {
                continue;
            }
            let parent = self.st.nodes[x as usize].parent;
            let mut alts = Vec::new();
            for (i, &a) in counted.iter().enumerate() {
                for &b in &counted[i + 1..] {
                    if let Some(d) = self.differ(a, b) {
                        base = self.union(base, d)?;
                        continue;
                    }
                    // the parent stays; `x` itself absorbs a child or merges into its parent;
                    // of two children the later one goes
                    let alt = if a == x && b == parent || b == x && a == parent {
                        Alt::Merge(parent, x, parent)
                    } else if a == x {
                        Alt::Merge(x, b, x)
                    } else if b == x {
                        Alt::Merge(x, a, x)
                    } else if a == parent {
                        Alt::Merge(x, b, a)
                    } else if b == parent {
                        Alt::Merge(x, a, b)
                    } else {
                        Alt::Merge(x, a.max(b), a.min(b))
                    };
                    alts.push(alt);
                }
            }
            self.push_dirty(x)?;
            self.choose(alts, base)?;
            return Ok(true);
        }
        Ok(false)
    }

    /// Whether `x` has the successors that an at-least restriction asks for.
    fn satisfied(&mut self, x: u32, n: u32, r: u32, q: u32) -> Result<bool, Stop> {
        let with: Vec<u32> = self
            .neighbours(x, r)
            .into_iter()
            .map(|e| e.0)
            .filter(|&y| self.has(y, q))
            .collect();
        if n == 1 {
            return Ok(!with.is_empty());
        }
        // some `n` of them differ pairwise
        fn pick(
            search: &mut Search<'_, '_, '_>,
            with: &[u32],
            taken: &mut Vec<u32>,
            n: usize,
        ) -> Result<bool, Stop> {
            search.tick()?;
            if taken.len() == n {
                return Ok(true);
            }
            if taken.len() + with.len() < n {
                return Ok(false);
            }
            for (i, &y) in with.iter().enumerate() {
                if taken.iter().all(|&t| search.differ(t, y).is_some()) {
                    taken.push(y);
                    if pick(search, &with[i + 1..], taken, n)? {
                        return Ok(true);
                    }
                    taken.pop();
                }
            }
            Ok(false)
        }
        pick(self, &with, &mut Vec::new(), n as usize)
    }

    fn same(&self, a: u32, b: u32) -> bool {
        let (x, y) = (&self.st.nodes[a as usize], &self.st.nodes[b as usize]);
        a == b
            || (x.sig == y.sig
                && x.label.len() == y.label.len()
                && x.self_roles.len() == y.self_roles.len()
                && x.label.iter().zip(&y.label).all(|(p, q)| p.0 == q.0)
                && x.self_roles
                    .iter()
                    .zip(&y.self_roles)
                    .all(|(p, q)| p.0 == q.0))
    }

    /// Which nodes are blocked. A node is blocked by a node made before it that is not
    /// blocked when the two have the same label, their parents have the same label and
    /// the edges from the parents hold the same properties, and a node below a blocked
    /// node is blocked with it. A node is made after its parent, so the order holds
    /// every ancestor before a node, as pairwise anywhere blocking asks (Motik, Shearer
    /// and Horrocks, "Hypertableau reasoning for description logics", JAIR 36, 2009).
    fn blocking(&mut self) -> Result<Vec<bool>, Stop> {
        let n = self.st.nodes.len();
        let bytes = n * (1 + 4 * size_of::<(u64, u64, u64)>() + 2 * size_of::<Vec<u32>>());
        self.mem.room(bytes, self.s)?;
        let mut blocked = vec![false; n];
        let mut seen: HashMap<(u64, u64, u64), Vec<u32>> = HashMap::new();
        for x in 0..n as u32 {
            if x % 32 == 0 {
                self.tick()?;
            }
            let node = &self.st.nodes[x as usize];
            if node.pruned || node.parent == u32::MAX {
                continue;
            }
            let parent = node.parent;
            if blocked[parent as usize] {
                blocked[x as usize] = true;
                continue;
            }
            let edge = node
                .up
                .iter()
                .fold(0u64, |h, e| h.wrapping_mul(31).wrapping_add(mix(e.0)));
            let key = (node.sig, self.st.nodes[parent as usize].sig, edge);
            let found = seen.get(&key).is_some_and(|earlier| {
                earlier.iter().any(|&t| {
                    let other = &self.st.nodes[t as usize];
                    other.up.len() == node.up.len()
                        && other.up.iter().zip(&node.up).all(|(p, q)| p.0 == q.0)
                        && self.same(x, t)
                        && self.same(parent, other.parent)
                })
            });
            if found {
                blocked[x as usize] = true;
            } else {
                seen.entry(key).or_default().push(x);
            }
        }
        Ok(blocked)
    }

    /// Runs one rule. `true` when no rule applies, so the tree is complete.
    fn step(&mut self) -> Result<bool, Stop> {
        while let Some((x, c)) = self.st.agenda.pop() {
            if !self.st.nodes[x as usize].pruned {
                self.expand(x, c)?;
            }
        }
        while let Some(x) = self.st.data_dirty.pop() {
            if !self.st.nodes[x as usize].pruned {
                self.check_data(x)?;
            }
        }
        while let Some((x, c)) = self.st.ors.pop() {
            if self.st.nodes[x as usize].pruned {
                continue;
            }
            let Some(mut dep) = self.dep_of(x, c) else {
                continue;
            };
            let Con::Or(ds) = self.kb.cons[c as usize].clone() else {
                continue;
            };
            if ds.iter().any(|&d| self.has(x, d)) {
                continue;
            }
            // a disjunct whose negation the node has is refuted
            let mut open = Vec::new();
            for &d in ds.iter() {
                let not = self.kb.not(d, self.s)?;
                match self.dep_of(x, not) {
                    Some(e) => dep = self.union(dep, e)?,
                    None => open.push(Alt::Add(x, d)),
                }
            }
            self.choose(open, dep)?;
            return Ok(false);
        }
        while let Some(x) = self.st.dirty.pop() {
            if !self.st.nodes[x as usize].pruned && self.most(x)? {
                return Ok(false);
            }
        }
        // Each at-least restriction that lacks a successor at a node that is not blocked
        // makes its successors. The nodes blocked are read once for all of them, and a
        // restriction whose node a successor made in this pass would block makes
        // successors that the next pass blocks.
        self.mem
            .room(self.st.leasts.len() * size_of::<(u32, u32)>(), self.s)?;
        let queue = std::mem::take(&mut self.st.leasts);
        let mut kept = Vec::with_capacity(queue.len());
        let mut blocked: Option<Vec<bool>> = None;
        let mut fire = Vec::new();
        for &(x, c) in &queue {
            let Con::Least(n, r, q) = self.kb.cons[c as usize] else {
                continue;
            };
            self.tick()?;
            if self.st.nodes[x as usize].pruned || self.satisfied(x, n, r, q)? {
                continue;
            }
            if blocked.is_none() {
                blocked = Some(self.blocking()?);
            }
            if blocked.as_ref().is_some_and(|table| table[x as usize]) {
                kept.push((x, c));
            } else {
                fire.push((x, c, n, r, q));
            }
        }
        // the list kept takes the place of the queue, whose buffer was as large or larger
        self.mem
            .give(queue.capacity().saturating_sub(kept.capacity()) * size_of::<(u32, u32)>());
        self.st.leasts = kept;
        if fire.is_empty() {
            return Ok(true);
        }
        for (x, c, n, r, q) in fire {
            let Some(dep) = self.dep_of(x, c) else {
                continue;
            };
            let mut made = Vec::with_capacity(n as usize);
            for _ in 0..n {
                let y = self.node(x)?;
                self.add(y, q, dep)?;
                self.link(y, r, dep)?;
                made.push(y);
            }
            for (i, &a) in made.iter().enumerate() {
                for &b in &made[i + 1..] {
                    self.set_distinct(a, b, dep)?;
                }
            }
        }
        Ok(false)
    }

    /// Whether the concepts of `root` hold together at some element. `None` past a
    /// bound of the call. On `Some(true)` the state holds a complete tree.
    fn run(&mut self, root: &[u32]) -> Result<Option<bool>, Error> {
        let mut pending = self.start(root).err();
        loop {
            let stop = match pending.take() {
                Some(stop) => stop,
                None => match self.step() {
                    Ok(true) => return Ok(Some(true)),
                    Ok(false) => continue,
                    Err(stop) => stop,
                },
            };
            match stop {
                Stop::Clash(dep) => match self.retreat(dep) {
                    Ok(true) => {}
                    Ok(false) => return Ok(Some(false)),
                    Err(stop) => pending = Some(stop),
                },
                Stop::Over => return Ok(None),
                Stop::Fail(e) => return Err(e),
            }
        }
    }

    fn start(&mut self, root: &[u32]) -> Result<(), Stop> {
        let x = self.node(u32::MAX)?;
        for &c in root {
            self.add(x, c, 0)?;
        }
        Ok(())
    }
}

/// One test of the concepts `root`. On a model, `atoms` takes the named classes of the
/// root's label. `None` past a bound of the call.
fn test(
    kb: &mut Kb,
    root: &[u32],
    atoms: &mut Vec<u32>,
    work: &mut usize,
    tests: &mut usize,
    s: &Scratch<'_>,
) -> Result<Option<bool>, Error> {
    *tests += 1;
    let mut search = Search {
        kb,
        s,
        st: State::default(),
        deps: Deps::new(),
        stack: Vec::new(),
        mem: Ledger::new(),
        work,
    };
    let verdict = search.run(root);
    atoms.clear();
    if let Ok(Some(true)) = verdict
        && let Some(node) = search.st.nodes.first()
    {
        for &(c, _) in &node.label {
            if let Con::Atom(a) = search.kb.cons[c as usize] {
                atoms.push(a);
            }
        }
        atoms.sort_unstable();
    }
    search.mem.free(s);
    verdict
}

/// The inclusions between named classes that the module entails of each class of
/// `seed`, and of `owl:Thing` with `top`, beyond the rows of the lower bound, as axioms
/// with the number of tests made. `None` when the module is outside the fragment or has
/// no model, and past the call's bounds.
pub(super) fn settle(
    module: &[&K],
    seed: &[&Class],
    top: bool,
    low: &Taxonomy,
    rows: &Closure,
    s: &Scratch<'_>,
) -> Result<Option<(Vec<K>, usize)>, Error> {
    let mark = s.meter.mark();
    let Some(mut kb) = Kb::read(module, s)? else {
        debug_assert_eq!(s.meter.mark(), mark);
        return Ok(None);
    };
    let found = rows_of(&mut kb, seed, top, low, rows, s);
    kb.mem.free(s);
    match &found {
        Ok(Some((out, _))) => {
            debug_assert_eq!(
                s.meter.mark(),
                mark.saturating_add(vec_bytes(out))
                    .saturating_add(heap(out))
            );
        }
        Ok(None) | Err(_) => {
            debug_assert_eq!(s.meter.mark(), mark);
        }
    }
    found
}

fn rows_of(
    kb: &mut Kb,
    seed: &[&Class],
    top: bool,
    low: &Taxonomy,
    rows: &Closure,
    s: &Scratch<'_>,
) -> Result<Option<(Vec<K>, usize)>, Error> {
    struct MeterFree<'a> {
        meter: &'a Meter<'a>,
        bytes: usize,
    }
    impl Drop for MeterFree<'_> {
        fn drop(&mut self) {
            self.meter.free(self.bytes);
        }
    }
    struct OwnedAxioms<'a> {
        meter: &'a Meter<'a>,
        axioms: Vec<K>,
        heap: usize,
    }
    impl OwnedAxioms<'_> {
        fn push(&mut self, k: K, s: &Scratch<'_>) -> Result<(), Error> {
            let h = dl_reduce::axiom_retained_heap_bytes(&k);
            s.grow(h)?;
            self.heap = self.heap.saturating_add(h);
            s.push(&mut self.axioms, k)
        }

        fn into_vec(mut self) -> Vec<K> {
            self.heap = 0;
            std::mem::take(&mut self.axioms)
        }
    }
    impl Drop for OwnedAxioms<'_> {
        fn drop(&mut self) {
            self.meter
                .free(self.heap.saturating_add(vec_bytes(&self.axioms)));
        }
    }

    let mut out = OwnedAxioms {
        meter: s.meter,
        axioms: Vec::new(),
        heap: 0,
    };
    let mut work = WORK;
    let mut tests = 0usize;
    // the lower bound's node of each named class of the module
    let node_bytes = kb.atoms.len().saturating_mul(size_of::<u32>());
    s.grow(node_bytes)?;
    let _node_guard = MeterFree {
        meter: s.meter,
        bytes: node_bytes,
    };
    let mut node_of: Vec<u32> = Vec::with_capacity(kb.atoms.len());
    for class in &kb.atoms {
        node_of.push(low.node_of(class).map_or(u32::MAX, |n| n as u32));
    }
    let mut atoms: Vec<u32> = Vec::new();
    let mut open: Vec<u32> = Vec::new();
    let mut proved: Vec<u32> = Vec::new();
    // `owl:Thing` first, whose row every other row holds, and then the classes
    let things = top.then_some(None);
    for subject in things
        .into_iter()
        .chain(seed.iter().map(|&class| Some(class)))
    {
        let (me, mine, below) = match subject {
            None => (None, rows.top, thing()),
            Some(class) => {
                let Some(&a) = kb.atom_of.get(class) else {
                    continue;
                };
                let mine = node_of[a as usize];
                if mine == u32::MAX || mine == rows.bottom {
                    continue;
                }
                (Some(a), mine, C::Class(class.clone()))
            }
        };
        let mut root = Vec::with_capacity(2);
        if let Some(a) = me {
            root.push(kb.intern(Con::Atom(a), s)?);
        }
        let Some(sat) = test(kb, &root, &mut atoms, &mut work, &mut tests, s)? else {
            return Ok(None);
        };
        if !sat {
            // a module without a model contradicts the upper bound that had one
            if me.is_none() {
                return Ok(None);
            }
            out.push(K::SubClassOf(below.clone(), nothing()), s)?;
            continue;
        }
        // the classes that the lower bound already proves above this one are settled
        let known = |d: u32| {
            let n = node_of[d as usize];
            n != u32::MAX && rows.has(mine, n)
        };
        open.clear();
        open.extend(
            atoms
                .iter()
                .copied()
                .filter(|&d| Some(d) != me && !known(d)),
        );
        proved.clear();
        while let Some(&d) = open.first() {
            // a class that the lower bound proves above a proved one follows
            let follows = proved.iter().any(|&p| {
                let (n, m) = (node_of[p as usize], node_of[d as usize]);
                n != u32::MAX && m != u32::MAX && n != rows.bottom && rows.has(n, m)
            });
            if follows {
                open.remove(0);
                continue;
            }
            root.truncate(usize::from(me.is_some()));
            root.push(kb.intern(Con::Not(d), s)?);
            let Some(sat) = test(kb, &root, &mut atoms, &mut work, &mut tests, s)? else {
                return Ok(None);
            };
            if sat {
                // the model refutes every candidate outside its root's label
                open.retain(|c| atoms.binary_search(c).is_ok());
                open.retain(|&c| c != d);
            } else {
                out.push(
                    K::SubClassOf(below.clone(), C::Class(kb.atoms[d as usize].clone())),
                    s,
                )?;
                proved.push(d);
                open.remove(0);
            }
        }
    }
    Ok(Some((out.into_vec(), tests)))
}

#[cfg(test)]
mod tests;
