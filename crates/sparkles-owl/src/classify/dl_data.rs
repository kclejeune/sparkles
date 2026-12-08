//! The valid clauses of a datatype checker component for Tier D (F24, "The disjunctive
//! rules", roadmap items 768, 1385 and 1386).
//!
//! Tier D takes the data restrictions of a run, rooted or not and with counting or
//! without it, as atoms of the datatype checker. Small components supply static clauses,
//! and large components supply clauses on demand to the same Hyper inferences. A data atom holds of one element, so the
//! clauses hold wherever the rules bring an element's facts together, in a context, at a
//! constant or in the successor that two equal successors become. A clause `⊓S ⊑ ⊔Q`
//! relates a set `S` of the component's head atoms, those a context may hold, to a set
//! `Q` of its body atoms, those that occur negatively and so fire rules. It is valid
//! when no element holds every atom of `S` and none of `Q`, which the checker decides as
//! one problem over the properties of both sets and the properties above them, with
//! their ranges, their functionality and the disjoint pairs among them. A clause with an
//! empty `Q` is a conflict.
//!
//! The enumeration emits each valid pair that no emitted pair subsumes, where `(S', Q')`
//! subsumes `(S, Q)` when `S' ⊆ S` and `Q' ⊆ Q`. These are the minimal unsatisfiable sets
//! of the elements, the head atoms and the negations of the body atoms, without a head
//! atom beside the negation of an equal body atom, since such a pair holds whatever the
//! theory says (roadmap item 1388). A minimal set is connected under the links of
//! [`Run::links`]: an at-least atom and an at-most atom over a property at or below the
//! at-most's property, whose ranges may meet, and two at-least atoms over properties below
//! one functional property or below two disjoint properties. Of two sets of elements
//! without a link between them, each with values for its own atoms, the union of the two
//! sets of values, each value with the properties that its atoms of either side give it,
//! holds both, since a value of one side counts toward no maximum and no functional or
//! disjoint property of the other. A set of at-most atoms alone holds of an element
//! without values, so every minimal set holds an atom of the at-least kind. The
//! enumeration visits the connected sets that hold one by size, each from its one parent,
//! the set without its last element whose removal leaves a connected set that holds one.
//! It extends only the sets that are satisfiable and contain no emitted set, so its work
//! follows the satisfiable connected sets and the clauses rather than every set of heads.
//!
//! Every answer is exact or the enumeration declines as a whole. It declines past its
//! cap on visited sets and checks, on an answer past the checker's bounds or turning on a
//! value space the checker does not count, and on a body atom without a negation. A stop
//! of the caller, its deadline, cancellation or memory budget, is [`Outcome::Stopped`],
//! which the caller reads from its own stop and never takes for a decline.
//!
//! [`wire`] gives a Tier D run its clauses. It takes every checker atom of the run as a
//! head atom, since a disjunct of a clause may hold of a context without a positive
//! occurrence, and the atoms in the negative positions that the index registers, the left
//! sides of inclusions, disjointness, clause bodies and qualifiers with the fillers of
//! their existential restrictions, as the body atoms. A clause with at most one body atom
//! is an inclusion, and one with more is a clause of Tier D.

use super::dtcheck::atoms::Halted;
use super::dtcheck::range::{Ranges, Rid};
use super::dtcheck::solve::{self, Answer, Atom, Bounds, Problem, Prop, Why};
use super::index::{Axioms, BOTTOM, Ex, Interner, Node, Role as IxRole, RoleName};
use crate::vocab;
use std::cell::Cell;
use std::sync::Arc;

mod lazy;
pub(super) use lazy::Theory;
use lazy::{LazyJob, Scalar, lazy_scalar};

/// A data property of a component: the properties above it, closed and without itself,
/// its ranges and whether it is functional.
#[derive(Clone, Debug, Default)]
pub struct Role {
    pub supers: Vec<usize>,
    pub ranges: Vec<Rid>,
    pub functional: bool,
}

/// One component: its properties, its disjoint pairs, among them a property disjoint
/// from itself, which is empty, and its head and body atoms, whose property indices are
/// those of `roles`.
pub struct Component<'a> {
    pub roles: &'a [Role],
    pub disjoint: &'a [(usize, usize)],
    pub heads: &'a [Atom],
    pub body: &'a [Atom],
}

/// A valid clause `⊓heads[s] ⊑ ⊔body[q]`, with sorted indices.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Clause {
    pub s: Vec<u32>,
    pub q: Vec<u32>,
}

/// Why the enumeration declined.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Declined {
    /// it passed its cap on visited sets and checks
    Cap,
    /// a check passed the checker's bound on properties, types or search nodes
    Bound,
    /// a check turned on a value space the checker does not count
    Uncounted,
    /// a body atom has no negation the checker holds
    Negation,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    Clauses(Vec<Clause>),
    Declined(Declined),
    /// the caller's stop came, or one of its admissions refused
    Stopped,
}

/// What the enumeration may spend.
pub struct Limits<'a> {
    /// the most sets visited and checks made together, and a [`LINKS`]-th of the pairs of
    /// elements whose link the enumeration reads
    pub cap: usize,
    pub bounds: Bounds,
    /// the caller's stop, read every [`POLL`] steps and by every check
    pub stop: &'a dyn Fn() -> bool,
    /// admits growth of the shared ranges, as [`solve::check_bounded`] asks
    pub admit_ranges: &'a dyn Fn(usize) -> bool,
    /// admits (positive) and releases (negative) temporary bytes
    pub mem: &'a dyn Fn(isize) -> bool,
    /// admits bytes that the answer retains
    pub keep: &'a dyn Fn(usize) -> bool,
}

/// The steps between two polls of the caller's stop.
pub const POLL: usize = 64;

/// The default cap on visited sets and checks of one component.
pub const CAP: usize = 1 << 16;

/// The pairs of elements whose link the enumeration may read for each unit of its cap.
pub const LINKS: u64 = 64;

/// What tests read of [`wire`]: whether its preparation and publication admit every
/// allocation before it, how far a loop runs past a latched stop, and refusals and stops
/// injected at the n-th admission or poll of the meter.
#[cfg(test)]
pub(super) mod probe {
    use super::Halted;
    use std::cell::Cell;

    /// One phase under the counting allocator: its allocation events, the most bytes it
    /// admitted, the largest excess of live bytes over admitted bytes at an allocation,
    /// and the allocation events after a refusal in the phase.
    #[derive(Clone, Copy, Default, Debug)]
    pub struct Phase {
        pub events: usize,
        pub admitted: usize,
        pub over: usize,
        pub after_refusal: usize,
    }

    #[derive(Clone, Copy, Debug)]
    pub struct RowAdmission {
        pub base: usize,
        pub scratch: usize,
        pub ledger: usize,
        pub peak: usize,
        pub bytes: usize,
    }

    impl RowAdmission {
        pub fn required(self) -> usize {
            self.base + self.scratch + self.ledger + self.bytes
        }
    }

    #[derive(Clone, Copy, Default, Debug)]
    pub struct Report {
        pub prepare: Phase,
        pub publish: Phase,
        /// the phase of an injected refusal or stop: 1 the preparation, 2 the
        /// enumeration, 3 the publication
        pub refused_in: u8,
        pub stopped_in: u8,
        /// the first stop carried from the meter to the run
        pub halted: Option<Halted>,
        /// the loop steps the meter saw after it latched a stop
        pub after_latch: usize,
        /// the bytes the axioms kept past the scratch the guard held at its commit
        pub excess: usize,
        pub grows: usize,
        pub polls: usize,
        /// the construction of the shared ranges' first table, and how many the attempt
        /// made
        pub table: Phase,
        pub tables: usize,
        /// the bytes of the refreshed baseline before the attempt, and the Tier D
        /// clauses the axioms held then
        pub base: usize,
        pub dl_clauses: usize,
        pub dl_capacity: usize,
        /// the meter's steps in the walk of the roots of the body atoms, in the first
        /// count of the held bytes and in the publication
        pub root_ticks: usize,
        pub held_ticks: usize,
        pub publish_ticks: usize,
        pub scalar: usize,
        pub scalar_work: usize,
        pub scalar_entry_poll: usize,
        pub scalar_entry_grow: usize,
        pub definition_memo: usize,
        pub scalar_row_admission: Option<RowAdmission>,
        pub ground_work: usize,
        pub connected_work: usize,
        pub connected_solves: usize,
        pub connected_width: usize,
    }

    thread_local! {
        /// measure the preparation and the publication
        pub static ON: Cell<bool> = const { Cell::new(false) };
        /// start the publication with full destinations
        pub static FULL: Cell<bool> = const { Cell::new(false) };
        /// spare slots reserved in the Tier D clauses before the attempt counts them
        pub static SPARE: Cell<usize> = const { Cell::new(0) };
        /// refuse the n-th admission, from 1
        pub static REFUSE: Cell<Option<usize>> = const { Cell::new(None) };
        /// stop at the n-th poll, from 1
        pub static STOP: Cell<Option<usize>> = const { Cell::new(None) };
        pub static STOP_AS_TIMEOUT: Cell<bool> = const { Cell::new(false) };
        /// Force or disable the scalar route for tests of the same component.
        pub static EAGER_ONLY: Cell<bool> = const { Cell::new(false) };
        pub static NO_MEMO: Cell<bool> = const { Cell::new(false) };
        pub static SCALAR: Cell<Option<bool>> = const { Cell::new(None) };
        pub static PHASE: Cell<u8> = const { Cell::new(0) };
        pub static REFUSED_AT: Cell<usize> = const { Cell::new(0) };
        pub static REPORT: Cell<Report> = const { Cell::new(Report {
            prepare: Phase { events: 0, admitted: 0, over: 0, after_refusal: 0 },
            publish: Phase { events: 0, admitted: 0, over: 0, after_refusal: 0 },
            refused_in: 0, stopped_in: 0, halted: None, after_latch: 0, excess: 0, grows: 0, polls: 0,
            table: Phase { events: 0, admitted: 0, over: 0, after_refusal: 0 },
            tables: 0, base: 0, dl_clauses: 0, dl_capacity: 0, root_ticks: 0, held_ticks: 0,
            publish_ticks: 0, scalar: 0, scalar_work: 0, ground_work: 0,
            scalar_entry_poll: 0, scalar_entry_grow: 0,
            definition_memo: 0, scalar_row_admission: None,
            connected_work: 0, connected_solves: 0, connected_width: 0,
        }) };
    }

    pub fn update(f: impl FnOnce(&mut Report)) {
        REPORT.with(|r| {
            let mut v = r.get();
            f(&mut v);
            r.set(v);
        });
    }

    /// Clears the report and the injections.
    pub fn reset() {
        REPORT.with(|r| r.set(Report::default()));
        REFUSE.with(|c| c.set(None));
        STOP.with(|c| c.set(None));
        STOP_AS_TIMEOUT.with(|c| c.set(false));
        SCALAR.with(|c| c.set(None));
        NO_MEMO.with(|c| c.set(false));
        SPARE.with(|c| c.set(0));
        PHASE.with(|c| c.set(0));
    }

    fn events() -> usize {
        let s = super::super::numeric::tests::sample();
        s.alloc_events + s.realloc_events
    }

    /// The allocation events so far of the measured phase.
    pub fn now() -> usize {
        events()
    }

    /// Runs one phase, measured when [`ON`] is set.
    pub fn phase<T>(p: u8, f: impl FnOnce() -> T) -> T {
        PHASE.with(|c| c.set(p));
        if !ON.with(Cell::get) {
            let out = f();
            PHASE.with(|c| c.set(0));
            return out;
        }
        REFUSED_AT.with(|c| c.set(usize::MAX));
        super::super::numeric::tests::admit_begin();
        let (out, s) = super::super::numeric::tests::measure(f);
        let (admitted, over) = super::super::numeric::tests::admit_end();
        let at = REFUSED_AT.with(Cell::get);
        let total = s.alloc_events + s.realloc_events;
        let ph = Phase {
            events: total,
            admitted,
            over,
            after_refusal: total.saturating_sub(at),
        };
        update(|r| match p {
            1 => r.prepare = ph,
            2 => r.table = ph,
            _ => r.publish = ph,
        });
        PHASE.with(|c| c.set(0));
        out
    }
}

#[cfg(not(test))]
mod probe {
    #[inline(always)]
    pub fn phase<T>(_: u8, f: impl FnOnce() -> T) -> T {
        f()
    }
}

/// A set of atom indices as a bit mask.
#[derive(Clone, PartialEq, Eq)]
struct Mask(Vec<u64>);

impl Mask {
    fn new(n: usize) -> Mask {
        Mask(vec![0; n.div_ceil(64)])
    }
    fn of(n: usize, ix: &[usize]) -> Mask {
        let mut m = Mask::new(n);
        for &i in ix {
            m.0[i / 64] |= 1 << (i % 64);
        }
        m
    }
    fn within(&self, other: &Mask) -> bool {
        self.0.iter().zip(&other.0).all(|(a, b)| a & !b == 0)
    }
    /// The bytes of a mask over `n` atoms, before it is made.
    fn bytes_of(n: usize) -> usize {
        n.div_ceil(64).saturating_mul(8)
    }
}

/// The bytes of the tables that number the properties of one check.
fn numbering_bytes(roles: usize) -> usize {
    roles.saturating_mul(std::mem::size_of::<Option<usize>>() + std::mem::size_of::<usize>())
}

/// The scratch of the enumeration of a component with `nh` heads and `nb` body atoms: the
/// set of heads, and for one visit the masks, the candidates, the combination and its set.
#[cfg(test)]
fn visit_bytes(nh: usize, nb: usize) -> usize {
    let usize_ = std::mem::size_of::<usize>();
    nh.saturating_mul(usize_)
        .saturating_add(Mask::bytes_of(nh))
        .saturating_add(Mask::bytes_of(nb).saturating_mul(3))
        .saturating_add(nb.saturating_mul(usize_).saturating_mul(3))
}

struct Run<'c, 'l> {
    c: &'c Component<'c>,
    l: &'l Limits<'l>,
    /// the negations of the body atoms
    neg: Vec<Atom>,
    work: usize,
    /// the steps of the inner loops, which read the stop and count toward no cap
    ticks: usize,
    /// the emitted pairs as masks over the heads and the body
    found: Vec<(Mask, Mask)>,
    out: Vec<Clause>,
    /// the bytes that `found` and `out` hold, which the caller admitted as retained or,
    /// for `found`, as temporary
    temp: usize,
}

/// Why a step ended the enumeration.
enum End {
    Declined(Declined),
    Stopped,
}

/// The links between the elements of a component, a row of bits for each element, and
/// the class of each element's atom, the first head equal to it, so that a head and the
/// negation of an equal body atom, which may not stand together, share a class.
struct Graph {
    n: usize,
    /// the words of a row
    w: usize,
    adj: Vec<u64>,
    /// the first head equal to the element's atom, `u32::MAX` for a body atom equal to no
    /// head
    class: Vec<u32>,
    /// whether an element's atom is of the at-least kind; a set of at-most atoms alone
    /// holds of an element without values
    least: Vec<bool>,
}

impl Graph {
    fn linked(&self, a: usize, b: usize) -> bool {
        self.adj[a * self.w + b / 64] & (1 << (b % 64)) != 0
    }
    fn link(&mut self, a: usize, b: usize) {
        self.adj[a * self.w + b / 64] |= 1 << (b % 64);
        self.adj[b * self.w + a / 64] |= 1 << (a % 64);
    }
    fn row(&self, a: usize) -> &[u64] {
        &self.adj[a * self.w..(a + 1) * self.w]
    }
    /// Whether one element is a head and the other the negation of an equal body atom.
    fn clash(&self, a: usize, b: usize, nh: usize) -> bool {
        (a < nh) != (b < nh) && self.class[a] != u32::MAX && self.class[a] == self.class[b]
    }
}

/// The reused buffers of [`Run::levels`], which [`graph_bytes`] counts.
struct Scratch {
    nbrs: Vec<u64>,
    u: Vec<u32>,
    s: Vec<usize>,
    q: Vec<usize>,
    marks: Vec<bool>,
    stack: Vec<u32>,
    hm: Mask,
    bm: Mask,
}

/// The satisfiable sets of one size, with the bytes they hold as admitted.
#[derive(Default)]
struct Level {
    sets: Vec<Vec<u32>>,
    held: usize,
}

/// The bytes of the tables of [`Run::connected`] that follow the component's `nr`
/// properties and `nd` disjoint pairs, before they are made: the local number of each
/// property and the property of each local number, and the disjoint partners of the local
/// properties, as offsets, the offsets' copy that places them, and a list. The offsets
/// are `usize`, since a pair other than a self pair gives a partner to both properties, so
/// the list can hold twice as many entries as the pairs.
fn table_bytes(nr: usize, nd: usize) -> Option<usize> {
    let word = std::mem::size_of::<usize>();
    nr.checked_mul(4)?
        .checked_mul(2)?
        .checked_add(nr.checked_add(1)?.checked_mul(word)?.checked_mul(2)?)?
        .checked_add(nd.checked_mul(2)?.checked_mul(4)?)
}

/// The offsets of the partner lists from the counts that `off[x + 1]` holds for each local
/// property `x`, summed in place. A count is at most twice the pairs, which fits a
/// `usize` whenever the list's bytes do. `tick` is called once for each property.
fn partner_offsets<E>(
    off: &mut [usize],
    tick: &mut impl FnMut() -> Result<(), E>,
) -> Result<(), E> {
    for x in 1..off.len() {
        tick()?;
        off[x] += off[x - 1];
    }
    Ok(())
}

/// The bytes of the link graph and the scratch of [`Run::connected`] for `n` elements whose
/// properties and those above them are `m` local properties, before they are made: the
/// rows, the classes, the local properties at and above each element's property, the
/// functional and disjoint ones each at-least element meets, and for one candidate its
/// neighbours, its elements, its two masks and the marks and stack of a walk.
fn graph_bytes(n: usize, m: usize, nh: usize, nb: usize) -> Option<usize> {
    let w = n.div_ceil(64);
    let rw = m.div_ceil(64);
    let words = n
        .checked_mul(w)?
        .checked_add(n.checked_mul(rw)?.checked_mul(2)?)?
        .checked_add(w)?;
    // the classes, the set, the marks and the stack, the kinds and the two lists of indices
    let small = n
        .checked_mul(4)?
        .checked_mul(4)?
        .checked_add(
            n.checked_mul(std::mem::size_of::<usize>())?
                .checked_mul(2)?,
        )?
        .checked_add(n)?;
    words
        .checked_mul(8)?
        .checked_add(small)?
        .checked_add(Mask::bytes_of(nh))?
        .checked_add(Mask::bytes_of(nb))
}

/// The properties that the links read, those of the elements and the ones above them,
/// numbered locally, with the disjoint partners of each among them.
struct LocalRoles {
    /// the local number of each property of the component, `u32::MAX` for one that no
    /// element's property is at or below
    of: Vec<u32>,
    /// the component's number of each local property
    back: Vec<u32>,
    /// the partners of local property `x` are `part[off[x]..off[x + 1]]`
    off: Vec<usize>,
    part: Vec<u32>,
}

#[cfg(test)]
thread_local! {
    /// The units of loop work of the enumeration, counted where the work is done apart from
    /// the ticks, which the tests read between polls of the stop.
    static VISITS: Cell<u64> = const { Cell::new(0) };
}

/// Counts `n` units of loop work for the tests.
#[cfg(test)]
fn visit(n: usize) {
    VISITS.with(|v| v.set(v.get() + n as u64));
}

impl Run<'_, '_> {
    /// One unit of the work of an inner loop, which reads the stop every [`POLL`] units.
    fn tick(&mut self) -> Result<(), End> {
        self.ticks += 1;
        if self.ticks.is_multiple_of(POLL) && (self.l.stop)() {
            return Err(End::Stopped);
        }
        Ok(())
    }

    /// `words` units of work over the words of a row, each a tick.
    fn tick_words(&mut self, words: usize) -> Result<(), End> {
        for _ in 0..words {
            self.tick()?;
        }
        Ok(())
    }

    /// The atom of an element: a head, or the negation of a body atom.
    fn element(&self, e: usize) -> Atom {
        let nh = self.c.heads.len();
        if e < nh {
            self.c.heads[e]
        } else {
            self.neg[e - nh]
        }
    }

    /// The minimal unsatisfiable sets of the elements, by the connected sets that hold an
    /// atom of the at-least kind, with every table admitted before it is made (roadmap
    /// item 1388). The tables that follow the component's properties are linear in them,
    /// and the graph reads only the properties of the elements and those above them, so a
    /// component with many properties and few atoms holds little.
    fn connected(&mut self, r: &mut Ranges) -> Result<(), End> {
        let (nh, nb) = (self.c.heads.len(), self.c.body.len());
        let n = nh + nb;
        let nr = self.c.roles.len();
        let Some(tables) = table_bytes(nr, self.c.disjoint.len()) else {
            return Err(End::Declined(Declined::Cap));
        };
        let tables = isize::try_from(tables).unwrap_or(isize::MAX);
        if !(self.l.mem)(tables) {
            return Err(End::Stopped);
        }
        let end = self.local_roles(n).and_then(|loc| {
            let m = loc.back.len();
            let Some(bytes) = graph_bytes(n, m, nh, nb) else {
                return Err(End::Declined(Declined::Cap));
            };
            let scratch = isize::try_from(bytes).unwrap_or(isize::MAX);
            if !(self.l.mem)(scratch) {
                return Err(End::Stopped);
            }
            let end = self.links(r, n, &loc).and_then(|g| self.levels(r, &g));
            (self.l.mem)(-scratch);
            end
        });
        (self.l.mem)(-tables);
        end
    }

    /// The local properties of the elements, in the tables that [`table_bytes`] counted.
    fn local_roles(&mut self, n: usize) -> Result<LocalRoles, End> {
        let roles = self.c.roles;
        let nr = roles.len();
        let mut of = vec![u32::MAX; nr];
        let mut back: Vec<u32> = Vec::with_capacity(nr);
        for e in 0..n {
            self.tick()?;
            let p = match self.element(e) {
                Atom::AtLeast(p, ..) | Atom::AtMost(p, ..) => p,
            };
            for x in std::iter::once(p).chain(roles[p].supers.iter().copied()) {
                self.tick()?;
                if of[x] == u32::MAX {
                    of[x] = back.len() as u32;
                    back.push(x as u32);
                }
            }
        }
        // the partners among the local properties, counted and then placed
        let m = back.len();
        let mut off = vec![0usize; m + 1];
        for &(x, y) in self.c.disjoint {
            self.tick()?;
            let (lx, ly) = (of[x], of[y]);
            if lx != u32::MAX && ly != u32::MAX {
                off[lx as usize + 1] += 1;
                if lx != ly {
                    off[ly as usize + 1] += 1;
                }
            }
        }
        partner_offsets(&mut off, &mut || self.tick())?;
        let mut part = vec![0u32; off[m]];
        let mut fill = off.clone();
        for &(x, y) in self.c.disjoint {
            self.tick()?;
            let (lx, ly) = (of[x], of[y]);
            if lx != u32::MAX && ly != u32::MAX {
                part[fill[lx as usize]] = ly;
                fill[lx as usize] += 1;
                if lx != ly {
                    part[fill[ly as usize]] = lx;
                    fill[ly as usize] += 1;
                }
            }
        }
        drop(fill);
        Ok(LocalRoles {
            of,
            back,
            off,
            part,
        })
    }

    /// The link graph of the elements, which [`Run::connected`] admitted.
    fn links(&mut self, r: &mut Ranges, n: usize, loc: &LocalRoles) -> Result<Graph, End> {
        let roles = self.c.roles;
        let rw = loc.back.len().div_ceil(64);
        let nh = self.c.heads.len();
        let has = |m: &[u64], i: usize| m[i / 64] & (1 << (i % 64)) != 0;
        let set = |m: &mut [u64], i: usize| m[i / 64] |= 1 << (i % 64);
        // the local properties at and above each element's property, and for an at-least
        // element the functional ones among them and the disjoint partners of them
        let mut up = vec![0u64; n * rw];
        let mut fd = vec![0u64; n * rw];
        for e in 0..n {
            self.tick()?;
            let (p, least) = match self.element(e) {
                Atom::AtLeast(p, ..) => (p, true),
                Atom::AtMost(p, ..) => (p, false),
            };
            let row = e * rw..(e + 1) * rw;
            for x in std::iter::once(p).chain(roles[p].supers.iter().copied()) {
                #[cfg(test)]
                visit(1);
                self.tick()?;
                let lx = loc.of[x] as usize;
                set(&mut up[row.clone()], lx);
                if least {
                    if roles[x].functional {
                        set(&mut fd[row.clone()], lx);
                    }
                    for &y in &loc.part[loc.off[lx]..loc.off[lx + 1]] {
                        #[cfg(test)]
                        visit(1);
                        self.tick()?;
                        set(&mut fd[row.clone()], y as usize);
                    }
                }
            }
        }
        let w = n.div_ceil(64);
        let mut g = Graph {
            n,
            w,
            adj: vec![0u64; n * w],
            class: vec![u32::MAX; n],
            least: (0..n)
                .map(|e| matches!(self.element(e), Atom::AtLeast(..)))
                .collect(),
        };
        // the class of each element, read from the heads in order
        for e in 0..n {
            let atom = if e < nh {
                self.c.heads[e]
            } else {
                self.c.body[e - nh]
            };
            for i in 0..nh.min(if e < nh { e + 1 } else { nh }) {
                self.tick()?;
                if self.c.heads[i] == atom {
                    g.class[e] = i as u32;
                    break;
                }
            }
        }
        for a in 0..n {
            for b in a + 1..n {
                self.tick()?;
                if g.clash(a, b, nh) {
                    continue;
                }
                let linked = match (self.element(a), self.element(b)) {
                    (Atom::AtMost(..), Atom::AtMost(..)) => false,
                    (Atom::AtLeast(..), Atom::AtLeast(..)) => {
                        let mut meet = false;
                        for k in 0..rw {
                            #[cfg(test)]
                            visit(1);
                            self.tick()?;
                            if fd[a * rw + k] & up[b * rw + k] != 0
                                || fd[b * rw + k] & up[a * rw + k] != 0
                            {
                                meet = true;
                                break;
                            }
                        }
                        meet
                    }
                    (Atom::AtLeast(_, _, ra), Atom::AtMost(x, _, rm)) => {
                        has(&up[a * rw..(a + 1) * rw], loc.of[x] as usize)
                            && self.may_meet(r, ra, rm)?
                    }
                    (Atom::AtMost(x, _, rm), Atom::AtLeast(_, _, ra)) => {
                        has(&up[b * rw..(b + 1) * rw], loc.of[x] as usize)
                            && self.may_meet(r, ra, rm)?
                    }
                };
                if linked {
                    g.link(a, b);
                }
            }
        }
        Ok(g)
    }

    /// Whether two ranges may share a value, `false` only when their meet is empty.
    fn may_meet(&self, r: &mut Ranges, a: Rid, b: Rid) -> Result<bool, End> {
        let m = r
            .meet_bounded(a, b, self.l.admit_ranges)
            .map_err(|_| End::Stopped)?;
        Ok(r.is_empty_bounded(m, self.l.admit_ranges)
            .map_err(|_| End::Stopped)?
            != Some(true))
    }

    /// The sets by size from the single heads. A set of the next size comes from a set of
    /// this size that is satisfiable and holds no emitted set, with one neighbour more,
    /// and only from its parent, so each set is visited once.
    fn levels(&mut self, r: &mut Ranges, g: &Graph) -> Result<(), End> {
        let (nh, nb) = (self.c.heads.len(), self.c.body.len());
        let n = g.n;
        // the scratch that `graph_bytes` counted
        let mut sc = Scratch {
            nbrs: vec![0u64; g.w],
            u: Vec::with_capacity(n),
            s: Vec::with_capacity(n),
            q: Vec::with_capacity(n),
            marks: vec![false; n],
            stack: Vec::with_capacity(n),
            hm: Mask::new(nh),
            bm: Mask::new(nb),
        };
        let mut level = Level::default();
        let mut end = self.singles(r, g, &mut level);
        while end.is_ok() && !level.sets.is_empty() {
            let mut next = Level::default();
            end = self.next_level(r, g, &mut sc, &level, &mut next);
            (self.l.mem)(-isize::try_from(level.held).unwrap_or(isize::MAX));
            level = next;
        }
        (self.l.mem)(-isize::try_from(level.held).unwrap_or(isize::MAX));
        drop(level);
        drop(sc);
        end
    }

    /// The single elements of the at-least kind: an unsatisfiable one is emitted, and a
    /// satisfiable one is kept.
    fn singles(&mut self, r: &mut Ranges, g: &Graph, level: &mut Level) -> Result<(), End> {
        let nh = self.c.heads.len();
        for e in 0..g.n {
            if !g.least[e] {
                continue;
            }
            self.step()?;
            let (s, q): (&[usize], &[usize]) = if e < nh {
                (&[e], &[])
            } else {
                (&[], &[e - nh])
            };
            let (s, q) = (s.to_vec(), q.to_vec());
            if self.unsat(r, &s, &q)? {
                self.emit(&s, &q)?;
            } else {
                self.keep(level, &[e as u32])?;
            }
        }
        Ok(())
    }

    /// The sets one larger than those of `level`.
    fn next_level(
        &mut self,
        r: &mut Ranges,
        g: &Graph,
        sc: &mut Scratch,
        level: &Level,
        next: &mut Level,
    ) -> Result<(), End> {
        let nh = self.c.heads.len();
        #[cfg(test)]
        probe::update(|p| p.connected_width = level.sets.first().map_or(0, |t| t.len() + 1));
        for t in &level.sets {
            // the neighbours of the set without its elements; one that clashes with an
            // element is skipped below
            #[cfg(test)]
            visit(g.w);
            self.tick_words(g.w)?;
            sc.nbrs.fill(0);
            for &m in t {
                #[cfg(test)]
                visit(g.w);
                self.tick_words(g.w)?;
                for (a, b) in sc.nbrs.iter_mut().zip(g.row(m as usize)) {
                    *a |= b;
                }
            }
            for &m in t {
                sc.nbrs[m as usize / 64] &= !(1 << (m % 64));
            }
            // the neighbours by their set bits, each a visit
            for wi in 0..sc.nbrs.len() {
                let mut bits = sc.nbrs[wi];
                while bits != 0 {
                    let f = wi * 64 + bits.trailing_zeros() as usize;
                    bits &= bits - 1;
                    self.step()?;
                    if t.iter().any(|&m| g.clash(m as usize, f, nh)) {
                        continue;
                    }
                    sc.u.clear();
                    sc.u.extend_from_slice(t);
                    let at = sc.u.partition_point(|&x| (x as usize) < f);
                    sc.u.insert(at, f as u32);
                    if self.parent(g, &sc.u, &mut sc.marks, &mut sc.stack)? != Some(f as u32) {
                        continue;
                    }
                    let split = sc.u.partition_point(|&x| (x as usize) < nh);
                    sc.hm.0.fill(0);
                    sc.bm.0.fill(0);
                    sc.s.clear();
                    sc.q.clear();
                    for &x in &sc.u[..split] {
                        sc.hm.0[x as usize / 64] |= 1 << (x % 64);
                        sc.s.push(x as usize);
                    }
                    for &x in &sc.u[split..] {
                        let j = x as usize - nh;
                        sc.bm.0[j / 64] |= 1 << (j % 64);
                        sc.q.push(j);
                    }
                    if self.subsumed_polled(&sc.hm, &sc.bm)? {
                        continue;
                    }
                    if self.unsat(r, &sc.s, &sc.q)? {
                        self.emit(&sc.s, &sc.q)?;
                    } else {
                        self.keep(next, &sc.u)?;
                    }
                }
            }
        }
        Ok(())
    }

    /// Keeps a satisfiable set for the next size, admitting its copy and the growth of the
    /// list, whose new buffer is admitted whole while the old one lives, and whose old
    /// buffers stay counted until the level ends.
    fn keep(&mut self, level: &mut Level, set: &[u32]) -> Result<(), End> {
        let item = std::mem::size_of::<Vec<u32>>();
        let cap = level.sets.capacity();
        let more = if level.sets.len() == cap {
            cap.max(4)
        } else {
            0
        };
        let grow = if more > 0 {
            cap.saturating_add(more).saturating_mul(item)
        } else {
            0
        };
        let bytes = set.len().saturating_mul(4).saturating_add(grow);
        if !(self.l.mem)(isize::try_from(bytes).unwrap_or(isize::MAX)) {
            return Err(End::Stopped);
        }
        level.held = level.held.saturating_add(bytes);
        level.sets.reserve_exact(more);
        level.sets.push(set.to_vec());
        Ok(())
    }

    /// The element whose removal gives the set's parent: the last one whose removal leaves
    /// a connected set with an element of the at-least kind, or `None` for a single
    /// element.
    fn parent(
        &mut self,
        g: &Graph,
        u: &[u32],
        marks: &mut [bool],
        stack: &mut Vec<u32>,
    ) -> Result<Option<u32>, End> {
        if u.len() < 2 {
            return Ok(None);
        }
        for skip in (0..u.len()).rev() {
            let first = if skip == 0 { u[1] } else { u[0] };
            if !u
                .iter()
                .enumerate()
                .any(|(i, &y)| i != skip && g.least[y as usize])
            {
                continue;
            }
            // a walk of the rest from its first element
            stack.clear();
            stack.push(first);
            marks[first as usize] = true;
            let mut reached = 1;
            while let Some(x) = stack.pop() {
                for (i, &y) in u.iter().enumerate() {
                    self.tick()?;
                    if i != skip && !marks[y as usize] && g.linked(x as usize, y as usize) {
                        marks[y as usize] = true;
                        reached += 1;
                        stack.push(y);
                    }
                }
            }
            for &y in u {
                marks[y as usize] = false;
            }
            if reached == u.len() - 1 {
                return Ok(Some(u[skip]));
            }
        }
        Ok(None)
    }

    /// [`Run::subsumed`], each emitted pair a tick, so the stop is read every [`POLL`]
    /// pairs.
    fn subsumed_polled(&mut self, s: &Mask, q: &Mask) -> Result<bool, End> {
        for i in 0..self.found.len() {
            #[cfg(test)]
            visit(1);
            self.tick()?;
            let (fs, fq) = &self.found[i];
            if fs.within(s) && fq.within(q) {
                return Ok(true);
            }
        }
        Ok(false)
    }

    fn step(&mut self) -> Result<(), End> {
        self.work += 1;
        if self.work > self.l.cap {
            return Err(End::Declined(Declined::Cap));
        }
        if self.work.is_multiple_of(POLL) && (self.l.stop)() {
            return Err(End::Stopped);
        }
        Ok(())
    }

    #[cfg(test)]
    fn subsumed(&self, s: &Mask, q: &Mask) -> Result<bool, End> {
        for (i, (fs, fq)) in self.found.iter().enumerate() {
            if i % POLL == POLL - 1 && (self.l.stop)() {
                return Err(End::Stopped);
            }
            if fs.within(s) && fq.within(q) {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Whether the heads `s` with the negations of the body atoms `q` are unsatisfiable.
    fn unsat(&mut self, r: &mut Ranges, s: &[usize], q: &[usize]) -> Result<bool, End> {
        self.step()?;
        #[cfg(test)]
        probe::update(|p| p.connected_solves += 1);
        let roles = self.c.roles;
        let atoms = s
            .iter()
            .map(|&i| self.c.heads[i])
            .chain(q.iter().map(|&j| self.neg[j]));
        let tables = isize::try_from(numbering_bytes(roles.len())).unwrap_or(isize::MAX);
        if !(self.l.mem)(tables) {
            return Err(End::Stopped);
        }
        let result = (|| {
            let mut at: Vec<Option<usize>> = vec![None; roles.len()];
            let mut used: Vec<usize> = Vec::with_capacity(roles.len());
            let mut reads = 0usize;
            let mut tick = || {
                reads += 1;
                if reads.is_multiple_of(POLL) && (self.l.stop)() {
                    return Err(End::Stopped);
                }
                Ok(())
            };
            let mut props = 0usize;
            for a in atoms.clone() {
                let p = role_of(a);
                for x in std::iter::once(p).chain(roles[p].supers.iter().copied()) {
                    tick()?;
                    if at[x].is_none() {
                        at[x] = Some(used.len());
                        used.push(x);
                        props = props.saturating_add(property_bytes(&roles[x]));
                    }
                }
            }
            let bytes = props
                .saturating_add(std::mem::size_of_val(self.c.disjoint))
                .saturating_add(
                    (s.len() + q.len())
                        .saturating_add(used.len())
                        .saturating_mul(std::mem::size_of::<Atom>()),
                );
            let est = isize::try_from(bytes).unwrap_or(isize::MAX);
            if !(self.l.mem)(est) {
                return Err(End::Stopped);
            }
            let answer = (|| {
                let mut p = Problem {
                    props: Vec::with_capacity(used.len()),
                    disjoint: Vec::with_capacity(self.c.disjoint.len()),
                    atoms: Vec::with_capacity(s.len() + q.len() + used.len()),
                };
                for &r in &used {
                    tick()?;
                    let mut supers = Vec::with_capacity(roles[r].supers.len());
                    for &sp in &roles[r].supers {
                        tick()?;
                        if let Some(id) = at[sp] {
                            supers.push(id);
                        }
                    }
                    let mut ranges = Vec::with_capacity(roles[r].ranges.len());
                    for &range in &roles[r].ranges {
                        tick()?;
                        ranges.push(range);
                    }
                    p.props.push(Prop { supers, ranges });
                    if roles[r].functional {
                        p.atoms.push(Atom::AtMost(at[r].unwrap(), 1, Ranges::FULL));
                    }
                }
                for &(x, y) in self.c.disjoint {
                    tick()?;
                    if let (Some(i), Some(j)) = (at[x], at[y]) {
                        p.disjoint.push((i, j));
                    }
                }
                for a in atoms {
                    tick()?;
                    p.atoms.push(with_role(a, at[role_of(a)].unwrap()));
                }
                match solve::check_bounded(
                    r,
                    &p,
                    &self.l.bounds,
                    self.l.stop,
                    self.l.admit_ranges,
                    self.l.mem,
                ) {
                    Answer::Unsat => Ok(true),
                    Answer::Sat => Ok(false),
                    Answer::Unknown(Why::Bound) => Err(End::Declined(Declined::Bound)),
                    Answer::Unknown(Why::Uncounted) => Err(End::Declined(Declined::Uncounted)),
                    Answer::Unknown(Why::Stopped) => Err(End::Stopped),
                }
            })();
            (self.l.mem)(-est);
            answer
        })();
        (self.l.mem)(-tables);
        result
    }

    fn emit(&mut self, s: &[usize], q: &[usize]) -> Result<(), End> {
        // a full list doubles into a new buffer, admitted at its whole size while the
        // old one lives; the old buffers stay counted until the enumeration ends
        let more = |len: usize, cap: usize| if len == cap { cap.max(2) } else { 0 };
        let buffer = |cap: usize, more: usize, size: usize| {
            if more > 0 {
                cap.saturating_add(more).saturating_mul(size)
            } else {
                0
            }
        };
        let more_found = more(self.found.len(), self.found.capacity());
        let more_out = more(self.out.len(), self.out.capacity());
        let found = Mask::bytes_of(self.c.heads.len())
            .saturating_add(Mask::bytes_of(self.c.body.len()))
            .saturating_add(std::mem::size_of::<(Mask, Mask)>())
            .saturating_add(buffer(
                self.found.capacity(),
                more_found,
                std::mem::size_of::<(Mask, Mask)>(),
            ));
        let kept = s
            .len()
            .saturating_add(q.len())
            .saturating_mul(4)
            .saturating_add(std::mem::size_of::<Clause>())
            .saturating_add(buffer(
                self.out.capacity(),
                more_out,
                std::mem::size_of::<Clause>(),
            ));
        if !(self.l.mem)(isize::try_from(found).unwrap_or(isize::MAX)) {
            return Err(End::Stopped);
        }
        self.temp = self.temp.saturating_add(found);
        if !(self.l.keep)(kept) {
            return Err(End::Stopped);
        }
        self.found.reserve_exact(more_found);
        self.out.reserve_exact(more_out);
        let sm = Mask::of(self.c.heads.len(), s);
        let qm = Mask::of(self.c.body.len(), q);
        self.found.push((sm, qm));
        self.out.push(Clause {
            s: s.iter().map(|&i| i as u32).collect(),
            q: q.iter().map(|&j| j as u32).collect(),
        });
        Ok(())
    }

    #[cfg(test)]
    fn all(&mut self, r: &mut Ranges) -> Result<(), End> {
        let nh = self.c.heads.len();
        let scratch = isize::try_from(visit_bytes(nh, self.c.body.len())).unwrap_or(isize::MAX);
        if !(self.l.mem)(scratch) {
            return Err(End::Stopped);
        }
        let end = self.sets(r, nh);
        (self.l.mem)(-scratch);
        end
    }

    /// The sets of heads by size, whose scratch and that of one visit [`Run::all`] admits.
    #[cfg(test)]
    fn sets(&mut self, r: &mut Ranges, nh: usize) -> Result<(), End> {
        for k in 0..=nh {
            let mut s: Vec<usize> = (0..k).collect();
            loop {
                self.step()?;
                self.visit(r, &s)?;
                if !next_combination(&mut s, nh) {
                    break;
                }
            }
        }
        Ok(())
    }

    /// The sets `Q` of one set of heads, whose scratch, the masks, the candidates, the
    /// combination and its set, [`Run::all`] admitted.
    #[cfg(test)]
    fn visit(&mut self, r: &mut Ranges, s: &[usize]) -> Result<(), End> {
        let nb = self.c.body.len();
        let sm = Mask::of(self.c.heads.len(), s);
        let empty = Mask::new(nb);
        if self.subsumed(&sm, &empty)? {
            return Ok(());
        }
        if !s.is_empty() && self.unsat(r, s, &[])? {
            return self.emit(s, &[]);
        }
        // the body atoms that are no atom of `s`
        let mut cand: Vec<usize> = Vec::with_capacity(nb);
        cand.extend((0..nb).filter(|&j| !s.iter().any(|&i| self.c.heads[i] == self.c.body[j])));
        if cand.is_empty() {
            return Ok(());
        }
        // the check of every candidate together puts all their properties in one problem,
        // so an answer past the checker's bounds there leaves the smaller sets to decide
        match self.unsat(r, s, &cand) {
            Ok(false) => return Ok(()),
            Ok(true) | Err(End::Declined(Declined::Bound | Declined::Uncounted)) => {}
            Err(e) => return Err(e),
        }
        let mut pick: Vec<usize> = Vec::with_capacity(cand.len());
        let mut q: Vec<usize> = Vec::with_capacity(cand.len());
        for k in 1..=cand.len() {
            pick.clear();
            pick.extend(0..k);
            loop {
                self.step()?;
                q.clear();
                q.extend(pick.iter().map(|&x| cand[x]));
                let qm = Mask::of(nb, &q);
                if !self.subsumed(&sm, &qm)? && self.unsat(r, s, &q)? {
                    self.emit(s, &q)?;
                }
                if !next_combination(&mut pick, cand.len()) {
                    break;
                }
            }
        }
        Ok(())
    }
}

/// The valid clauses of a component, or why there are none.
pub fn clauses(r: &mut Ranges, c: &Component<'_>, l: &Limits<'_>) -> Outcome {
    if (l.stop)() {
        return Outcome::Stopped;
    }
    if !fits_entry(c, l) {
        return Outcome::Declined(Declined::Cap);
    }
    start(r, c, l, |run, r| run.connected(r))
}

/// Every head is checked as a conflict and every pair of elements read for its link.
fn fits_entry(c: &Component<'_>, l: &Limits<'_>) -> bool {
    let n = c.heads.len().saturating_add(c.body.len()) as u64;
    c.heads.len() <= l.cap && n.saturating_mul(n) <= (l.cap as u64).saturating_mul(LINKS)
}

/// The valid clauses by the enumeration of every set of heads and, for each, every set of
/// body atoms by size, which the tests compare with [`clauses`].
#[cfg(test)]
pub fn clauses_exhaustive(r: &mut Ranges, c: &Component<'_>, l: &Limits<'_>) -> Outcome {
    if (l.stop)() {
        return Outcome::Stopped;
    }
    if u32::try_from(c.heads.len())
        .ok()
        .and_then(|n| 1usize.checked_shl(n))
        .and_then(|sets| sets.checked_add(c.heads.len()))
        .is_none_or(|work| work > l.cap)
    {
        return Outcome::Declined(Declined::Cap);
    }
    start(r, c, l, |run, r| run.all(r))
}

/// Negates the body atoms and runs one enumeration.
fn start(
    r: &mut Ranges,
    c: &Component<'_>,
    l: &Limits<'_>,
    f: impl FnOnce(&mut Run<'_, '_>, &mut Ranges) -> Result<(), End>,
) -> Outcome {
    let neg_bytes = c.body.len().saturating_mul(std::mem::size_of::<Atom>());
    let neg_bytes = isize::try_from(neg_bytes).unwrap_or(isize::MAX);
    if !(l.mem)(neg_bytes) {
        return Outcome::Stopped;
    }
    let mut neg = Vec::with_capacity(c.body.len());
    for a in c.body {
        let Some(n) = a.negate() else {
            (l.mem)(-neg_bytes);
            return Outcome::Declined(Declined::Negation);
        };
        neg.push(n);
    }
    let mut run = Run {
        c,
        l,
        neg,
        work: 0,
        ticks: 0,
        found: Vec::new(),
        out: Vec::new(),
        temp: 0,
    };
    let end = f(&mut run, r);
    #[cfg(test)]
    probe::update(|p| p.connected_work = run.work);
    (l.mem)(-isize::try_from(run.temp).unwrap_or(isize::MAX));
    drop(run.neg);
    (l.mem)(-neg_bytes);
    match end {
        Ok(()) => Outcome::Clauses(run.out),
        Err(End::Declined(d)) => Outcome::Declined(d),
        Err(End::Stopped) => Outcome::Stopped,
    }
}

/// A component whose only positive lower bounds require individual values has a
/// least set of edges, given by those values and their superproperties. It satisfies
/// all upper bounds unless a single edge violates one or two distinct values reach a
/// functional property. An existential used only in the body is a query of that least
/// set, so its consequences follow from individual edges without any case analysis.
fn ground_clauses(
    r: &mut Ranges,
    c: &Component<'_>,
    positive: impl Fn(usize) -> bool,
    l: &Limits<'_>,
) -> Option<Outcome> {
    if (l.stop)() {
        return Some(Outcome::Stopped);
    }
    let Some(bytes) = c
        .heads
        .len()
        .checked_mul(std::mem::size_of::<usize>())
        .and_then(|n| isize::try_from(n).ok())
    else {
        return Some(Outcome::Declined(Declined::Cap));
    };
    if !(l.mem)(bytes) {
        return Some(Outcome::Stopped);
    }
    let mut run = ClauseBuilder {
        l,
        work: 0,
        clauses: Vec::new(),
    };
    let result = run.ground(r, c, positive);
    #[cfg(test)]
    probe::update(|p| p.ground_work = run.work);
    (l.mem)(-bytes);
    match result {
        Ok(true) => Some(Outcome::Clauses(run.clauses)),
        Ok(false) => None,
        Err(End::Declined(why)) => Some(Outcome::Declined(why)),
        Err(End::Stopped) => Some(Outcome::Stopped),
    }
}

struct ClauseBuilder<'a> {
    l: &'a Limits<'a>,
    work: usize,
    clauses: Vec<Clause>,
}

impl ClauseBuilder<'_> {
    fn step(&mut self) -> Result<(), End> {
        self.work = self
            .work
            .checked_add(1)
            .filter(|&n| n <= self.l.cap)
            .ok_or(End::Declined(Declined::Cap))?;
        if self.work.is_multiple_of(POLL) && (self.l.stop)() {
            return Err(End::Stopped);
        }
        Ok(())
    }

    fn emit(&mut self, s: &[u32], q: &[u32]) -> Result<(), End> {
        let old = self.clauses.capacity();
        let more = if self.clauses.len() == old {
            old.max(4)
        } else {
            0
        };
        let growth = if more == 0 {
            0
        } else {
            old.checked_add(more)
                .and_then(|n| n.checked_mul(std::mem::size_of::<Clause>()))
                .ok_or(End::Declined(Declined::Cap))?
        };
        let bytes = growth
            .checked_add(std::mem::size_of_val(s))
            .and_then(|n| n.checked_add(std::mem::size_of_val(q)))
            .ok_or(End::Declined(Declined::Cap))?;
        if !(self.l.keep)(bytes) {
            return Err(End::Stopped);
        }
        self.clauses.reserve_exact(more);
        self.clauses.push(Clause {
            s: s.to_vec(),
            q: q.to_vec(),
        });
        Ok(())
    }

    /// The intersection test is exact when its left operand is a singleton.
    fn contains_point(&self, r: &mut Ranges, range: Rid, point: Rid) -> Result<bool, End> {
        if range == point || range == Ranges::FULL {
            return Ok(true);
        }
        let x = r
            .meet_bounded(range, point, self.l.admit_ranges)
            .map_err(|_| End::Stopped)?;
        r.is_empty_bounded(x, self.l.admit_ranges)
            .map_err(|_| End::Stopped)?
            .map(|empty| !empty)
            .ok_or(End::Declined(Declined::Uncounted))
    }

    fn disjoint(&mut self, c: &Component<'_>, a: usize, b: usize) -> Result<bool, End> {
        for &(p, q) in c.disjoint {
            self.step()?;
            if (reaches(c, a, p) && reaches(c, b, q)) || (reaches(c, a, q) && reaches(c, b, p)) {
                return Ok(true);
            }
        }
        Ok(false)
    }

    fn ranges(
        &mut self,
        r: &mut Ranges,
        c: &Component<'_>,
        p: usize,
        point: Rid,
    ) -> Result<bool, End> {
        for s in std::iter::once(p).chain(c.roles[p].supers.iter().copied()) {
            self.step()?;
            for &range in &c.roles[s].ranges {
                self.step()?;
                if !self.contains_point(r, range, point)? {
                    return Ok(false);
                }
            }
        }
        Ok(true)
    }

    fn shares_functional(&mut self, c: &Component<'_>, a: usize, b: usize) -> Result<bool, End> {
        for p in std::iter::once(a).chain(c.roles[a].supers.iter().copied()) {
            self.step()?;
            if c.roles[p].functional && reaches(c, b, p) {
                return Ok(true);
            }
        }
        Ok(false)
    }

    fn ground(
        &mut self,
        r: &mut Ranges,
        c: &Component<'_>,
        positive: impl Fn(usize) -> bool,
    ) -> Result<bool, End> {
        let mut points = Vec::with_capacity(c.heads.len());
        // A negated upper bound could require a value outside the points.
        for a in c.body {
            self.step()?;
            if !matches!(a, Atom::AtLeast(_, 1, _)) {
                return Ok(false);
            }
        }
        for (i, &a) in c.heads.iter().enumerate() {
            self.step()?;
            match a {
                Atom::AtLeast(_, 1, x) => {
                    let size = r
                        .size_bounded(x, self.l.admit_ranges)
                        .map_err(|_| End::Stopped)?;
                    if size.lo == 1 && size.hi == Some(1) {
                        points.push(i);
                    } else if positive(i) {
                        return Ok(false);
                    }
                }
                Atom::AtMost(_, 0, _) => {}
                _ => return Ok(false),
            }
        }

        // An impossible point has a unit conflict. Skip it in all larger clauses.
        let mut live = 0;
        for i in 0..points.len() {
            self.step()?;
            let at = points[i];
            let Atom::AtLeast(p, _, v) = c.heads[at] else {
                unreachable!()
            };
            if !self.ranges(r, c, p, v)? || self.disjoint(c, p, p)? {
                self.emit(&[at as u32], &[])?;
            } else {
                points[live] = at;
                live += 1;
            }
        }
        for (position, &at) in points[..live].iter().enumerate() {
            self.step()?;
            let Atom::AtLeast(p, _, v) = c.heads[at] else {
                unreachable!()
            };
            for &other in &points[position + 1..live] {
                self.step()?;
                let Atom::AtLeast(q, _, w) = c.heads[other] else {
                    unreachable!()
                };
                let clash = if self.contains_point(r, w, v)? {
                    self.disjoint(c, p, q)?
                } else {
                    self.shares_functional(c, p, q)?
                };
                if clash {
                    self.emit(&[at as u32, other as u32], &[])?;
                }
            }
            for (i, &bound) in c.heads.iter().enumerate() {
                self.step()?;
                if let Atom::AtMost(q, 0, x) = bound
                    && reaches(c, p, q)
                    && self.contains_point(r, x, v)?
                {
                    let a = at.min(i) as u32;
                    let b = at.max(i) as u32;
                    self.emit(&[a, b], &[])?;
                }
            }
            for (j, &query) in c.body.iter().enumerate() {
                self.step()?;
                let Atom::AtLeast(q, 1, x) = query else {
                    unreachable!()
                };
                if c.heads[at] != query && reaches(c, p, q) && self.contains_point(r, x, v)? {
                    self.emit(&[at as u32], &[j as u32])?;
                }
            }
        }
        Ok(true)
    }
}

const SCALAR_EXISTS: Atom = Atom::AtLeast(0, 1, Ranges::FULL);
const SCALAR_MAX: Atom = Atom::AtMost(0, 1, Ranges::FULL);

/// Select direct enumeration when the estimated eager work exceeds the component cap.
/// Check the shape and estimate before entering either eager enumerator.
fn scalar_clauses(
    r: &Ranges,
    c: &Component<'_>,
    positive: Option<impl Fn(usize) -> bool>,
    l: &Limits<'_>,
) -> Option<Outcome> {
    #[cfg(test)]
    let force = probe::SCALAR.with(Cell::get);
    #[cfg(not(test))]
    let force: Option<bool> = None;
    let [role] = c.roles else {
        return None;
    };
    let query = match c.body {
        [] => false,
        [SCALAR_EXISTS] => true,
        _ => return None,
    };
    if force == Some(false)
        || role.functional
        || !role.supers.is_empty()
        || !c.disjoint.is_empty()
        || !fits_entry(c, l)
    {
        return None;
    }
    // A cheap upper bound keeps the scan off the ordinary small-component path.
    let h = c.heads.len();
    if force.is_none()
        && ground_work(h, h, h, query, role.ranges.len()).is_none_or(|n| n <= l.cap)
        && connected_work(h, true, true, query).is_none_or(|n| n <= l.cap)
    {
        return None;
    }
    let string_only = match role.ranges.as_slice() {
        [] | [Ranges::FULL] => false,
        [range] if r.nf(*range).is_string_space() => true,
        _ => return None,
    };
    #[cfg(test)]
    probe::update(|p| {
        p.scalar_entry_poll = p.polls;
        p.scalar_entry_grow = p.grows;
    });
    if (l.stop)() {
        return Some(Outcome::Stopped);
    }
    let mut run = ClauseBuilder {
        l,
        work: 0,
        clauses: Vec::new(),
    };
    let result = run.scalar(r, c, &positive, string_only, query, force == Some(true));
    #[cfg(test)]
    probe::update(|p| p.scalar_work = run.work);
    match result {
        Ok(false) => None,
        _ if (l.stop)() => Some(Outcome::Stopped),
        Ok(true) => Some(Outcome::Clauses(run.clauses)),
        Err(End::Declined(why)) => Some(Outcome::Declined(why)),
        Err(End::Stopped) => Some(Outcome::Stopped),
    }
}

impl ClauseBuilder<'_> {
    /// Qualify before emitting. The supplied point set itself witnesses satisfiability,
    /// with one fresh value if existence is required and it is empty. A maximum of one
    /// rules out two distinct points. When the existence query is false the only
    /// possible witness is an empty set.
    fn scalar(
        &mut self,
        r: &Ranges,
        c: &Component<'_>,
        positive: &Option<impl Fn(usize) -> bool>,
        string_only: bool,
        query: bool,
        force: bool,
    ) -> Result<bool, End> {
        let (mut points, mut live, mut exists, mut maximum) = (0, 0, None, None);
        for (i, &head) in c.heads.iter().enumerate() {
            self.step()?;
            match head {
                SCALAR_EXISTS if exists.is_none() => exists = Some(i),
                SCALAR_MAX if maximum.is_none() => maximum = Some(i as u32),
                Atom::AtLeast(0, 1, range) => {
                    let Some(is_string) = r.nf(range).scalar_point_is_string() else {
                        return Ok(false);
                    };
                    points += 1;
                    live += usize::from(!string_only || is_string);
                }
                _ => return Ok(false),
            }
        }
        let ground = maximum.is_none()
            && positive
                .as_ref()
                .is_some_and(|positive| !exists.is_some_and(positive));
        let eager = if ground {
            ground_work(points, live, c.heads.len(), query, c.roles[0].ranges.len())
        } else {
            connected_work(live, exists.is_some(), maximum.is_some(), query)
        };
        if !force && eager.is_none_or(|n| n <= self.l.cap) {
            return Ok(false);
        }
        #[cfg(test)]
        probe::update(|p| p.scalar += 1);

        // Only a maximum needs a list of live points. The clauses themselves are
        // published through the ordinary told and conjunction indexes.
        let bytes = live
            .checked_mul(usize::from(maximum.is_some()))
            .and_then(|n| n.checked_mul(std::mem::size_of::<(u32, Rid)>()))
            .and_then(|n| isize::try_from(n).ok())
            .ok_or(End::Declined(Declined::Cap))?;
        if (self.l.stop)() || (bytes > 0 && !(self.l.mem)(bytes)) {
            return Err(End::Stopped);
        }
        let result = self.scalar_rows(r, c, string_only, query, maximum, live);
        if bytes > 0 {
            (self.l.mem)(-bytes);
        }
        result.map(|()| true)
    }

    fn scalar_rows(
        &mut self,
        r: &Ranges,
        c: &Component<'_>,
        string_only: bool,
        query: bool,
        maximum: Option<u32>,
        live: usize,
    ) -> Result<(), End> {
        let mut points = Vec::with_capacity(if maximum.is_some() { live } else { 0 });
        for (i, &head) in c.heads.iter().enumerate() {
            self.step()?;
            if let Atom::AtLeast(0, 1, range) = head
                && head != SCALAR_EXISTS
            {
                if string_only && r.nf(range).scalar_point_is_string() == Some(false) {
                    self.emit(&[i as u32], &[])?;
                } else if maximum.is_some() {
                    points.push((i as u32, range));
                }
            }
        }
        if query {
            for (i, &head) in c.heads.iter().enumerate() {
                self.step()?;
                if let Atom::AtLeast(0, 1, range) = head
                    && head != SCALAR_EXISTS
                    && (!string_only || r.nf(range).scalar_point_is_string() == Some(true))
                {
                    self.emit(&[i as u32], &[0])?;
                }
            }
        }
        if let Some(m) = maximum {
            for (at, &(p, v)) in points.iter().enumerate() {
                self.step()?;
                for &(q, w) in &points[at + 1..] {
                    self.step()?;
                    if v != w {
                        // The eager parent of a triple removes its larger point. Emit
                        // the same rows in that order and let conj_in sort expression
                        // IDs as usual. The prefix it interns participates in selection.
                        let mut s = [p, q, m];
                        s.sort_unstable();
                        self.emit(&s, &[])?;
                    }
                }
            }
        }
        Ok(())
    }
}

/// Ground scan work for this shape. Each pair of live, distinct points costs two
/// steps, and every live point scans all heads and body queries.
fn ground_work(k: usize, live: usize, h: usize, query: bool, ranges: usize) -> Option<usize> {
    let b = usize::from(query);
    b.checked_add(h)?
        .checked_add(k.checked_mul(ranges.checked_add(2)?)?)?
        .checked_add(live.checked_mul(h.checked_add(b)?.checked_add(1)?)?)?
        .checked_add(live.checked_mul(live.saturating_sub(1))?)
}

/// Connected work with all points live and distinct. The optional broad existential
/// contributes one lower bound. Each lower bound pairs with M, and each point with
/// the negated existence query. A surviving {E, point, M} generates one extension per
/// other point and per query. Dropping impossible points gives a lower bound.
fn connected_work(k: usize, exists: bool, maximum: bool, query: bool) -> Option<usize> {
    let s = k.checked_add(usize::from(exists))?;
    let b = usize::from(query);
    let singles_and_queries = s.checked_add(k.checked_mul(b)?)?.checked_mul(2)?;
    if !maximum {
        return Some(singles_and_queries);
    }
    let pairs = s.checked_mul(2)?;
    let pair_extensions = s.checked_mul(s.saturating_sub(1))?;
    let triples = pair_extensions / 2;
    let fourth = if exists {
        k.checked_mul(k.saturating_sub(1).checked_add(b)?)?
    } else {
        0
    };
    singles_and_queries
        .checked_add(pairs)?
        .checked_add(pair_extensions)?
        .checked_add(k.checked_mul(b)?)?
        .checked_add(triples)?
        .checked_add(fourth)
}

fn reaches(c: &Component<'_>, from: usize, to: usize) -> bool {
    from == to || c.roles[from].supers.binary_search(&to).is_ok()
}

/// Preselect a dense clique only when its lower bounds meet at one functional role.
/// The eager enumerator still enforces the full cap for every other component.
fn large_functional(c: &Component<'_>, cap: usize, m: &Meter<'_>) -> Option<bool> {
    let pairs = |n: usize| (n as u128) * (n.saturating_sub(1) as u128) / 2;
    if pairs(c.heads.len()) <= cap as u128 {
        return Some(false);
    }
    let bytes = c.roles.len() * size_of::<usize>();
    if !m.grow(bytes) {
        return None;
    }
    let result = (|| {
        let mut counts = vec![0usize; c.roles.len()];
        for &head in c.heads {
            if m.tick() {
                return None;
            }
            if let Atom::AtLeast(role, _, _) = head {
                for p in std::iter::once(role).chain(c.roles[role].supers.iter().copied()) {
                    if m.tick() {
                        return None;
                    }
                    if c.roles[p].functional {
                        counts[p] += 1;
                        if pairs(counts[p]) > cap as u128 {
                            return Some(true);
                        }
                    }
                }
            }
        }
        Some(false)
    })();
    m.release(bytes);
    result
}

/// What [`wire`] did for a run.
#[derive(Debug, PartialEq, Eq)]
pub enum Wired {
    /// The clauses are in the axioms. Reports the number of components with atoms and
    /// how many used the scalar route, maximum component dimensions, and clause and atom counts.
    Added {
        comps: usize,
        scalar: usize,
        heads: usize,
        body: usize,
        clauses: usize,
        atoms: usize,
    },
    /// the run leaves Tier D to the run without its data, and why
    Declined(String),
    /// the run's deadline, cancellation or memory budget stopped it, which the run's
    /// [`super::dtcheck::atoms::DtRun`] holds
    Stopped,
}

/// The admission and the stop of [`wire`]: a scratch guard on the run's budget, which
/// latches a refusal as [`Halted::Memory`], and the run's stop, which latches the stop it
/// sees once, since a caller's cancellation may answer true only once.
struct Meter<'a> {
    guard: std::cell::RefCell<Option<super::numeric::ScratchGuard>>,
    stop: &'a super::dtcheck::atoms::Stop,
    latched: Cell<Option<Halted>>,
    ticks: Cell<usize>,
}

impl Meter<'_> {
    fn grow(&self, bytes: usize) -> bool {
        if self.latched.get().is_some() {
            return false;
        }
        #[cfg(test)]
        {
            let mut n = 0;
            probe::update(|r| {
                r.grows += 1;
                n = r.grows;
            });
            if probe::REFUSE.with(std::cell::Cell::get) == Some(n) {
                let ph = probe::PHASE.with(std::cell::Cell::get);
                probe::update(|r| r.refused_in = ph);
                probe::REFUSED_AT.with(|c| c.set(probe::now()));
                self.latched.set(Some(Halted::Memory(1)));
                return false;
            }
        }
        let mut g = self.guard.borrow_mut();
        match g.as_mut().map(|g| g.grow(bytes)) {
            None | Some(Ok(())) => {
                #[cfg(test)]
                super::numeric::tests::admit_add(isize::try_from(bytes).unwrap_or(isize::MAX));
                true
            }
            Some(Err(super::Error::Memory { used, .. })) => {
                self.latched.set(Some(Halted::Memory(used.max(1))));
                false
            }
            Some(Err(_)) => {
                self.latched.set(Some(Halted::Cancelled));
                false
            }
        }
    }

    fn release(&self, bytes: usize) {
        if let Some(g) = self.guard.borrow_mut().as_mut() {
            let had = g.bytes();
            g.release(bytes);
            #[cfg(test)]
            super::numeric::tests::admit_add(-isize::try_from(had - g.bytes()).unwrap_or(0));
            #[cfg(not(test))]
            let _ = had;
        }
    }

    /// One step of a loop, which tests count once the meter has latched a stop.
    #[inline(always)]
    fn visit(&self) {
        #[cfg(test)]
        if self.latched.get().is_some() {
            probe::update(|r| r.after_latch += 1);
        }
    }

    fn stopped(&self) -> bool {
        if self.latched.get().is_some() {
            return true;
        }
        #[cfg(test)]
        {
            let mut n = 0;
            probe::update(|r| {
                r.polls += 1;
                n = r.polls;
            });
            if probe::STOP.with(std::cell::Cell::get) == Some(n) {
                let ph = probe::PHASE.with(std::cell::Cell::get);
                probe::update(|r| r.stopped_in = ph);
                let halt = if probe::STOP_AS_TIMEOUT.with(Cell::get) {
                    Halted::Timeout
                } else {
                    Halted::Cancelled
                };
                self.latched.set(Some(halt));
                return true;
            }
        }
        let h = self.stop.check();
        if h.is_some() {
            self.latched.set(h);
        }
        h.is_some()
    }

    /// One step of a loop of the preparation or the publication, which reads the stop
    /// every [`POLL`] steps.
    fn tick(&self) -> bool {
        self.visit();
        let t = self.ticks.get().wrapping_add(1);
        self.ticks.set(t);
        t.is_multiple_of(POLL) && self.stopped()
    }
}

/// Moves `v[i]` down the heap of `v[..n]` until neither child is larger.
fn sift<T: Ord + Copy>(v: &mut [T], mut i: usize, n: usize) {
    loop {
        let l = 2 * i + 1;
        if l >= n {
            return;
        }
        let c = if l + 1 < n && v[l + 1] > v[l] {
            l + 1
        } else {
            l
        };
        if v[i] >= v[c] {
            return;
        }
        v.swap(i, c);
        i = c;
    }
}

/// Sorts `v` in place, and with `dedup` removes repeats, stepping the meter between
/// bounded pieces of work: a list of at most [`POLL`] items sorts at once, and a longer
/// one by a heap sort that steps the meter at each sift, of at most a logarithm of its
/// length in moves. `false` once the meter stops, with `v` in some order.
fn sort_polled<T: Ord + Copy>(v: &mut Vec<T>, dedup: bool, m: &Meter<'_>) -> bool {
    let n = v.len();
    if n <= POLL {
        v.sort_unstable();
        if dedup {
            v.dedup();
        }
        return !m.tick();
    }
    for i in (0..n / 2).rev() {
        if m.tick() {
            return false;
        }
        sift(v, i, n);
    }
    for end in (1..n).rev() {
        if m.tick() {
            return false;
        }
        v.swap(0, end);
        sift(v, 0, end);
    }
    if dedup {
        let mut w = 1;
        for r in 1..n {
            if m.tick() {
                return false;
            }
            if v[r] != v[w - 1] {
                v[w] = v[r];
                w += 1;
            }
        }
        v.truncate(w);
    }
    true
}

/// Items grouped by a key, in the order the items come: the items of key `k` are
/// `items[start[k]..start[k + 1]]`.
struct Groups {
    start: Vec<u32>,
    items: Vec<u32>,
}

/// No key, for an item that no group takes.
const NO_KEY: u32 = u32::MAX;

impl Groups {
    fn of(&self, k: u32) -> &[u32] {
        let k = k as usize;
        match (self.start.get(k), self.start.get(k.wrapping_add(1))) {
            (Some(&a), Some(&b)) => &self.items[a as usize..b as usize],
            _ => &[],
        }
    }

    fn bytes(&self) -> usize {
        self.start
            .capacity()
            .saturating_add(self.items.capacity())
            .saturating_mul(std::mem::size_of::<u32>())
    }

    /// Groups the `(key, item)` pairs that `pairs` makes under the keys below `keys`.
    /// The pairs are counted first, so that both tables are admitted at their exact
    /// size before they are made, and every step reads the meter. `None` once it stops.
    fn of_pairs<I: Iterator<Item = (u32, u32)>>(
        keys: usize,
        pairs: impl Fn() -> I,
        m: &Meter<'_>,
    ) -> Option<Groups> {
        let u = std::mem::size_of::<u32>();
        let ends = keys.checked_add(1)?;
        if !m.grow(ends.saturating_mul(u)) {
            return None;
        }
        let mut start = vec![0u32; ends];
        let mut total = 0usize;
        for (k, _) in pairs() {
            if m.tick() {
                return None;
            }
            if (k as usize) < keys {
                start[k as usize + 1] += 1;
                total += 1;
            }
        }
        for i in 1..ends {
            if m.tick() {
                return None;
            }
            start[i] += start[i - 1];
        }
        if !m.grow(total.saturating_mul(u)) {
            return None;
        }
        let mut items = vec![0u32; total];
        // each key's start serves as its cursor, which ends at the next key's start
        for (k, x) in pairs() {
            if m.tick() {
                return None;
            }
            if (k as usize) < keys {
                let at = &mut start[k as usize];
                items[*at as usize] = x;
                *at += 1;
            }
        }
        for i in (1..ends).rev() {
            if m.tick() {
                return None;
            }
            start[i] = start[i - 1];
        }
        start[0] = 0;
        Some(Groups { start, items })
    }
}

/// The atoms in a polarity, by atom id. The walk marks each node when it is pushed
/// and ends at the first step that the meter stops.
fn atoms_in_position(
    it: &Interner,
    ax: &Axioms,
    positive: bool,
    m: &Meter<'_>,
) -> Option<Vec<bool>> {
    let n = it.nodes.len();
    let marks = n.saturating_add(it.dt.atoms.len());
    if !m.grow(marks) {
        return None;
    }
    let mut seen = vec![false; n];
    let mut out = vec![false; it.dt.atoms.len()];
    let mut roots: Vec<Ex> = Vec::new();
    let ex = std::mem::size_of::<Ex>();
    // the stack's buffer grows to a new one admitted at its whole size while the old one
    // lives, and the old one's bytes are released once it is gone
    let push = |roots: &mut Vec<Ex>, seen: &mut [bool], e: Ex| -> bool {
        let Some(s) = seen.get_mut(e as usize) else {
            return true;
        };
        if *s {
            return true;
        }
        *s = true;
        if roots.len() == roots.capacity() {
            let old = roots.capacity();
            let more = old.max(8);
            if !m.grow(old.saturating_add(more).saturating_mul(ex)) {
                return false;
            }
            roots.reserve_exact(more);
            m.release(old.saturating_mul(ex));
        }
        roots.push(e);
        true
    };
    #[cfg(test)]
    let ticks0 = m.ticks.get();
    let ok = 'roots: {
        let mut add = |e: Ex| !m.tick() && push(&mut roots, &mut seen, e);
        for &(a, b) in &ax.subs {
            if !add(if positive { b } else { a }) {
                break 'roots false;
            }
        }
        if positive {
            for &(_, e) in &ax.ranges {
                if !add(e) {
                    break 'roots false;
                }
            }
        } else {
            for d in &ax.disjoint {
                if m.tick() {
                    break 'roots false;
                }
                for &e in d {
                    if !add(e) {
                        break 'roots false;
                    }
                }
            }
            for k in &ax.keys {
                if !add(k.class) {
                    break 'roots false;
                }
            }
            if let Some(h) = &ax.horn {
                for &e in &h.premises {
                    if !add(e) {
                        break 'roots false;
                    }
                }
            }
        }
        if let Some(d) = &ax.dl {
            for (b, h) in &d.clauses {
                if m.tick() {
                    break 'roots false;
                }
                for &e in if positive { h } else { b } {
                    if !add(e) {
                        break 'roots false;
                    }
                }
            }
            if !positive {
                for &(_, _, _, b) in &d.atmost {
                    if !add(b) {
                        break 'roots false;
                    }
                }
                for (guard, _, _, b, _) in &d.lazy {
                    if guard.is_some_and(|g| !add(g)) || !add(*b) {
                        break 'roots false;
                    }
                }
            }
        }
        true
    };
    #[cfg(test)]
    if !positive {
        probe::update(|r| r.root_ticks = m.ticks.get().wrapping_sub(ticks0));
    }
    let mut ok = ok;
    while ok && let Some(e) = roots.pop() {
        if m.tick() {
            ok = false;
            break;
        }
        match it.nodes[e as usize] {
            Node::Conj(a, b) => {
                ok = push(&mut roots, &mut seen, a) && push(&mut roots, &mut seen, b);
            }
            Node::Exist(_, f) => ok = push(&mut roots, &mut seen, f),
            Node::Forall(_, f) if positive => ok = push(&mut roots, &mut seen, f),
            Node::DtAtom(id) => {
                if let Some(slot) = out.get_mut(id as usize) {
                    *slot = true;
                }
            }
            _ => {}
        }
    }
    let stack = roots.capacity().saturating_mul(ex);
    drop(roots);
    drop(seen);
    m.release(stack.saturating_add(n));
    ok.then_some(out)
}

/// One component's job: its roles, their local properties and disjoint pairs, and its
/// head and body atoms by atom id.
struct Job {
    roles: Vec<IxRole>,
    local: Vec<Role>,
    disjoint: Vec<(usize, usize)>,
    heads: Vec<u32>,
    body: Vec<u32>,
}

/// What [`prepare`] makes: the expression of each atom, and the jobs with their atoms.
struct Prepared {
    node_of: Vec<Option<Ex>>,
    jobs: Vec<Job>,
    atoms: Vec<(Vec<Atom>, Vec<Atom>)>,
    positive: Option<Vec<bool>>,
}

/// The jobs of the components with atoms, with every table admitted at its exact size
/// before it is made and the stop read at every step. The inputs that each role reads,
/// its ranges, its functionality and its disjoint pairs, are grouped by role and
/// component in counted tables, so the preparation is linear in the axioms beside the
/// closures of the properties.
fn prepare(it: &Interner, ax: &Axioms, all_body: bool, m: &Meter<'_>) -> Result<Prepared, Wired> {
    let Some(run) = it.dt_run.as_deref() else {
        return Err(Wired::Declined("no checker components".into()));
    };
    let u32_ = std::mem::size_of::<u32>();
    let atoms_n = it.dt.atoms.len();
    let roles_n = it.roles.len();
    if [
        roles_n,
        atoms_n,
        ax.dt_ranges.len(),
        ax.role_subs.len(),
        ax.dt_disjoint.len(),
    ]
    .iter()
    .any(|&n| n >= NO_KEY as usize)
    {
        return Err(Wired::Declined(
            "too many roles, atoms or inputs to number".into(),
        ));
    }
    if !m.grow(atoms_n.saturating_mul(std::mem::size_of::<Option<Ex>>())) {
        return Err(Wired::Stopped);
    }
    // the expression of each atom
    let mut node_of: Vec<Option<Ex>> = vec![None; atoms_n];
    for (e, n) in it.nodes.iter().enumerate() {
        if m.tick() {
            return Err(Wired::Stopped);
        }
        if let Node::DtAtom(id) = n
            && let Some(slot) = node_of.get_mut(*id as usize)
        {
            *slot = Some(e as Ex);
        }
    }
    // the component of each data role on the checker, and whether it is functional
    let flags = roles_n.saturating_mul(u32_.saturating_add(1));
    if !m.grow(flags) {
        return Err(Wired::Stopped);
    }
    let mut comp_of: Vec<u32> = vec![NO_KEY; roles_n];
    let mut comps_n = 0usize;
    for (r, name) in it.roles.iter().enumerate() {
        if m.tick() {
            return Err(Wired::Stopped);
        }
        if let RoleName::Data(d) = name
            && run.comps.checker(d)
            && let Some(c) = run.comps.component(d)
            && c < NO_KEY
        {
            comp_of[r] = c;
            comps_n = comps_n.max(c as usize + 1);
        }
    }
    let mut functional = vec![false; roles_n];
    for &r in &ax.functional {
        if m.tick() {
            return Err(Wired::Stopped);
        }
        if let Some(f) = functional.get_mut(r as usize) {
            *f = true;
        }
    }
    let comp = |r: IxRole| comp_of.get(r as usize).copied().unwrap_or(NO_KEY);
    for (id, k) in it.dt.atoms.iter().enumerate() {
        if m.tick() {
            return Err(Wired::Stopped);
        }
        if node_of[id].is_some() && comp(k.role) == NO_KEY {
            return Err(Wired::Declined(format!(
                "a data atom of role {} outside the checker",
                k.role
            )));
        }
    }
    let body = if all_body {
        None
    } else {
        match atoms_in_position(it, ax, false, m) {
            Some(b) => Some(b),
            None => return Err(Wired::Stopped),
        }
    };
    // the atoms and the roles of each component, in id order, each role's ranges by
    // their index and the properties right above it, and each component's disjoint
    // pairs by their index
    let Some(atoms_of) = Groups::of_pairs(
        comps_n,
        || {
            it.dt.atoms.iter().enumerate().map(|(id, k)| {
                let c = if node_of[id].is_some() {
                    comp(k.role)
                } else {
                    NO_KEY
                };
                (c, id as u32)
            })
        },
        m,
    ) else {
        return Err(Wired::Stopped);
    };
    let Some(roles_of) = Groups::of_pairs(comps_n, || (0..roles_n as u32).map(|r| (comp(r), r)), m)
    else {
        return Err(Wired::Stopped);
    };
    let Some(ranges_of) = Groups::of_pairs(
        roles_n,
        || {
            ax.dt_ranges
                .iter()
                .enumerate()
                .map(|(i, &(r, _))| (r, i as u32))
        },
        m,
    ) else {
        return Err(Wired::Stopped);
    };
    let Some(sup) = Groups::of_pairs(
        roles_n,
        || {
            ax.role_subs.iter().map(|&(a, b)| {
                if a != b && comp(a) != NO_KEY && comp(b) != NO_KEY {
                    (a, b)
                } else {
                    (NO_KEY, 0)
                }
            })
        },
        m,
    ) else {
        return Err(Wired::Stopped);
    };
    let Some(disjoint_of) = Groups::of_pairs(
        comps_n,
        || {
            ax.dt_disjoint.iter().enumerate().map(|(i, &(a, b))| {
                let c = comp(a);
                (if c == comp(b) { c } else { NO_KEY }, i as u32)
            })
        },
        m,
    ) else {
        return Err(Wired::Stopped);
    };
    let mut with_atoms = 0usize;
    for c in 0..comps_n as u32 {
        if m.tick() {
            return Err(Wired::Stopped);
        }
        with_atoms += usize::from(!atoms_of.of(c).is_empty());
    }
    if !m.grow(with_atoms.saturating_mul(
        std::mem::size_of::<Job>().saturating_add(std::mem::size_of::<(Vec<Atom>, Vec<Atom>)>()),
    )) {
        return Err(Wired::Stopped);
    }
    let mut jobs = Vec::with_capacity(with_atoms);
    let mut atoms = Vec::with_capacity(with_atoms);
    // the closure of one role: a mark of each role by the closure that met it, the
    // stack, and the roles met, each of which holds a role at most once
    let closure = roles_n.saturating_mul(u32_).saturating_mul(3);
    if !m.grow(closure) {
        return Err(Wired::Stopped);
    }
    let mut mark = vec![0u32; roles_n];
    let mut todo: Vec<IxRole> = Vec::with_capacity(roles_n);
    let mut met: Vec<IxRole> = Vec::with_capacity(roles_n);
    let mut stamp = 0u32;
    for c in 0..comps_n as u32 {
        if m.tick() {
            return Err(Wired::Stopped);
        }
        let heads_of = atoms_of.of(c);
        if heads_of.is_empty() {
            continue;
        }
        let roles_c = roles_of.of(c);
        let nr = roles_c.len();
        if !m.grow(nr.saturating_mul(u32_.saturating_add(std::mem::size_of::<Role>()))) {
            return Err(Wired::Stopped);
        }
        // in id order, so a role's index in the component is its place in `roles`
        let roles: Vec<IxRole> = roles_c.to_vec();
        let at = |r: IxRole| roles.binary_search(&r).ok();
        let mut local = Vec::with_capacity(nr);
        for &r in &roles {
            if m.tick() {
                return Err(Wired::Stopped);
            }
            // the properties above r, closed
            stamp += 1;
            todo.clear();
            met.clear();
            todo.push(r);
            while let Some(x) = todo.pop() {
                if m.tick() {
                    return Err(Wired::Stopped);
                }
                for &y in sup.of(x) {
                    if m.tick() {
                        return Err(Wired::Stopped);
                    }
                    if y != r && mark[y as usize] != stamp {
                        mark[y as usize] = stamp;
                        met.push(y);
                        todo.push(y);
                    }
                }
            }
            let ranges = ranges_of.of(r);
            let kept = met
                .len()
                .saturating_mul(std::mem::size_of::<usize>())
                .saturating_add(ranges.len().saturating_mul(std::mem::size_of::<Rid>()));
            if !m.grow(kept) {
                return Err(Wired::Stopped);
            }
            let mut supers: Vec<usize> = Vec::with_capacity(met.len());
            for &y in &met {
                if m.tick() {
                    return Err(Wired::Stopped);
                }
                if let Some(i) = at(y) {
                    supers.push(i);
                }
            }
            if !sort_polled(&mut supers, false, m) {
                return Err(Wired::Stopped);
            }
            let mut rs: Vec<Rid> = Vec::with_capacity(ranges.len());
            for &i in ranges {
                if m.tick() {
                    return Err(Wired::Stopped);
                }
                rs.push(ax.dt_ranges[i as usize].1);
            }
            local.push(Role {
                supers,
                ranges: rs,
                functional: functional[r as usize],
            });
        }
        let pairs = disjoint_of.of(c);
        if !m.grow(
            pairs
                .len()
                .saturating_mul(std::mem::size_of::<(usize, usize)>()),
        ) {
            return Err(Wired::Stopped);
        }
        let mut disjoint: Vec<(usize, usize)> = Vec::with_capacity(pairs.len());
        for &i in pairs {
            if m.tick() {
                return Err(Wired::Stopped);
            }
            let (a, b) = ax.dt_disjoint[i as usize];
            if let (Some(x), Some(y)) = (at(a), at(b)) {
                disjoint.push((x, y));
            }
        }
        if !sort_polled(&mut disjoint, true, m) {
            return Err(Wired::Stopped);
        }
        let nh = heads_of.len();
        let atom_bytes = nh.saturating_mul(
            u32_.saturating_add(std::mem::size_of::<Atom>())
                .saturating_mul(2),
        );
        if !m.grow(atom_bytes) {
            return Err(Wired::Stopped);
        }
        let heads: Vec<u32> = heads_of.to_vec();
        let mut body_c: Vec<u32> = Vec::with_capacity(nh);
        let mut h: Vec<Atom> = Vec::with_capacity(nh);
        let mut b: Vec<Atom> = Vec::with_capacity(nh);
        for &id in &heads {
            if m.tick() {
                return Err(Wired::Stopped);
            }
            let k = it.dt.atoms[id as usize];
            let i = at(k.role).expect("an atom's role in its component");
            let a = if k.at_least {
                Atom::AtLeast(i, k.n, k.range)
            } else {
                Atom::AtMost(i, k.n, k.range)
            };
            h.push(a);
            if body.as_ref().is_none_or(|bs| bs[id as usize]) {
                body_c.push(id);
                b.push(a);
            }
        }
        atoms.push((h, b));
        jobs.push(Job {
            roles,
            local,
            disjoint,
            heads,
            body: body_c,
        });
    }
    // the scratch of the preparation ends here, and the jobs stay admitted
    let scratch = flags
        .saturating_add(closure)
        .saturating_add(atoms_of.bytes())
        .saturating_add(roles_of.bytes())
        .saturating_add(ranges_of.bytes())
        .saturating_add(sup.bytes())
        .saturating_add(disjoint_of.bytes());
    drop((comp_of, functional, mark, todo, met));
    drop((atoms_of, roles_of, ranges_of, sup, disjoint_of));
    m.release(scratch);
    let positive = if ax.dl.as_ref().is_some_and(|d| d.root.is_some()) {
        Some(atoms_in_position(it, ax, true, m).ok_or(Wired::Stopped)?)
    } else {
        None
    };
    Ok(Prepared {
        node_of,
        jobs,
        atoms,
        positive,
    })
}

/// The bytes of the run's component and definition tables, which stay as they are while
/// the attempt runs, or `None` once the meter stops.
fn static_bytes(it: &Interner, m: &Meter<'_>) -> Option<usize> {
    let Some(run) = it.dt_run.as_deref() else {
        return Some(0);
    };
    let out = run
        .static_bytes_poll(&mut || if m.tick() { Err(()) } else { Ok(()) })
        .ok()?;
    #[cfg(test)]
    assert_eq!(out, run.static_bytes());
    Some(out)
}

/// The bytes the interner and the axioms take, in the units of the build's baseline and
/// of [`Interner::bytes`], with `stat` the bytes of the run's immutable tables from
/// [`static_bytes`], or `None` once the meter stops.
fn held_bytes(it: &Interner, ax: &Axioms, stat: usize, m: &Meter<'_>) -> Option<usize> {
    let ax_bytes = ax
        .bytes_poll(&mut |_| if m.tick() { Err(()) } else { Ok(()) })
        .ok()?;
    Some(
        it.core_bytes()
            .saturating_add(stat)
            .saturating_add(it.dt_run_memo_bytes())
            .saturating_add(it.canon_bytes())
            .saturating_add(ax_bytes),
    )
}

/// Puts the clauses into the axioms, or `None` once the meter stops. The output is sized
/// first, and the destinations, the axioms' subsumptions and clauses and the interner's
/// node table and map, are admitted at their new size and reserved before the first
/// clause enters, so that no push moves a table that the meter has not admitted. A
/// clause's two vectors are made at their exact size. The node growth is admitted at the
/// larger of the buffers it makes and the bytes the baseline counts for them, so that the
/// bytes the axioms keep never pass those admitted.
fn publish(
    it: &mut Interner,
    ax: &mut Axioms,
    jobs: &[Job],
    found: &[Vec<Clause>],
    node_of: &[Option<Ex>],
    m: &Meter<'_>,
) -> Option<usize> {
    let ex = std::mem::size_of::<Ex>();
    let (mut rows, mut conjs, mut subs, mut wide) = (0usize, 0usize, 0usize, 0usize);
    // every output steps the meter, an empty one too, and every clause in it
    for cs in found {
        if m.tick() {
            return None;
        }
        for cl in cs {
            if m.tick() {
                return None;
            }
            rows = rows.saturating_add(cl.s.len().saturating_add(cl.q.len()).saturating_mul(ex));
            conjs = conjs.saturating_add(cl.s.len().saturating_sub(1));
            if cl.q.len() <= 1 {
                subs += 1;
            } else {
                wide += 1;
            }
        }
    }
    let grows = |len: usize, cap: usize, more: usize, size: usize| {
        let end = len.saturating_add(more);
        if end > cap {
            end.saturating_mul(size)
        } else {
            0
        }
    };
    let subs_bytes = grows(
        ax.subs.len(),
        ax.subs.capacity(),
        subs,
        std::mem::size_of::<(Ex, Ex)>(),
    );
    let wide_bytes = match ax.dl.as_ref() {
        Some(d) => grows(
            d.clauses.len(),
            d.clauses.capacity(),
            wide,
            std::mem::size_of::<(Vec<Ex>, Vec<Ex>)>(),
        ),
        None if wide > 0 => return None,
        None => 0,
    };
    // the baseline counts a node's table entry and its map entry as one figure per slot
    let cap = it.nodes.capacity();
    let model = it
        .nodes
        .len()
        .saturating_add(conjs)
        .saturating_sub(cap)
        .saturating_mul(super::index::NODE_BYTES);
    let nodes_bytes = it
        .nodes_growth_bytes(conjs)
        .unwrap_or(usize::MAX)
        .max(model);
    if !m.grow(
        rows.saturating_add(subs_bytes)
            .saturating_add(wide_bytes)
            .saturating_add(nodes_bytes),
    ) {
        return None;
    }
    ax.subs.reserve_exact(subs);
    if let Some(d) = ax.dl.as_mut() {
        d.clauses.reserve_exact(wide);
    }
    it.reserve_nodes(conjs);
    let mut n_clauses = 0;
    for (j, cs) in jobs.iter().zip(found) {
        if m.tick() {
            return None;
        }
        for cl in cs {
            if m.tick() {
                return None;
            }
            n_clauses += 1;
            let mut s: Vec<Ex> = Vec::with_capacity(cl.s.len());
            for &i in &cl.s {
                s.push(node_of[j.heads[i as usize] as usize].expect("an atom's node"));
            }
            let mut q: Vec<Ex> = Vec::with_capacity(cl.q.len());
            for &i in &cl.q {
                q.push(node_of[j.body[i as usize] as usize].expect("an atom's node"));
            }
            match q.len() {
                0 | 1 => {
                    let lhs = super::dl_norm::conj_in(it, s);
                    ax.subs.push((lhs, q.first().copied().unwrap_or(BOTTOM)));
                }
                _ => ax
                    .dl
                    .as_mut()
                    .expect("a Tier D run's clauses")
                    .clauses
                    .push((s, q)),
            }
        }
    }
    Some(n_clauses)
}

/// The stop that a refusal of the budget latches.
fn halted(e: super::Error) -> Halted {
    match e {
        super::Error::Memory { used, .. } => Halted::Memory(used.max(1)),
        super::Error::Timeout => Halted::Timeout,
        _ => Halted::Cancelled,
    }
}

/// Latches the meter's stop, or a cancellation, in the run's `DtRun`.
fn latch(run: &mut Option<Box<super::dtcheck::atoms::DtRun>>, m: &Meter<'_>) -> Wired {
    let h = m.latched.get().unwrap_or(Halted::Cancelled);
    if let Some(run) = run.as_deref_mut() {
        run.stopped.get_or_insert(h);
        #[cfg(test)]
        probe::update(|r| r.halted = r.halted.or(run.stopped));
    }
    Wired::Stopped
}

/// Adds the valid clauses of every checker component of a Tier D run whose data
/// properties are all the checker's to `ax`, after its normalization. `all_body` takes
/// every atom as a body atom, which tests compare with the registered ones. A stop
/// latches in the run's `DtRun`, which the caller reads. The preparation, the
/// enumeration and the clauses that enter the axioms draw on one scratch guard, which
/// hands the bytes the axioms and the interner keep to the build's baseline at the end.
pub fn wire(
    it: &mut Interner,
    ax: &mut Axioms,
    all_body: bool,
    cap: usize,
    base_extra: usize,
) -> Wired {
    let Some(run) = it.dt_run.as_deref() else {
        return Wired::Declined("no checker components".into());
    };
    let stop_src = run.stop.clone();
    let budget = run.budget.clone();
    let guard = budget.as_ref().map(|b| b.scratch_guard());
    let m = Meter {
        guard: std::cell::RefCell::new(guard),
        stop: &stop_src,
        latched: Cell::new(None),
        ticks: Cell::new(0),
    };
    if m.stopped() {
        return latch(&mut it.dt_run, &m);
    }
    #[cfg(test)]
    if probe::FULL.with(Cell::get) {
        ax.subs.shrink_to_fit();
        if let Some(d) = ax.dl.as_mut() {
            d.clauses.shrink_to_fit();
        }
        it.shrink_nodes();
    }
    #[cfg(test)]
    {
        let spare = probe::SPARE.with(Cell::get);
        if let Some(d) = ax.dl.as_mut() {
            d.clauses.reserve_exact(spare);
            let (n, cap) = (d.clauses.len(), d.clauses.capacity());
            probe::update(|r| {
                r.dl_clauses = n;
                r.dl_capacity = cap;
            });
        }
    }
    // the bytes before the attempt adds to the axioms and the interner, which the
    // build's baseline holds
    #[cfg(test)]
    let ticks0 = m.ticks.get();
    let Some(stat) = static_bytes(it, &m) else {
        return latch(&mut it.dt_run, &m);
    };
    let Some(before) = held_bytes(it, ax, stat, &m) else {
        return latch(&mut it.dt_run, &m);
    };
    #[cfg(test)]
    probe::update(|r| {
        r.held_ticks = m.ticks.get().wrapping_sub(ticks0);
        r.base = before;
        r.definition_memo = it.dt_run_memo_bytes();
    });
    // The EL side last set the budget's baseline, before the Tier D normalization added
    // its axioms, so the baseline is brought up to what the interner and the axioms hold,
    // with the build's `base_extra` as its final baseline counts it, before the
    // preparation admits its scratch beside it.
    if let Some(b) = &budget
        && let Err(e) = b.refresh_base(before.saturating_add(base_extra))
    {
        if let Some(run) = it.dt_run.as_deref_mut() {
            run.stopped.get_or_insert(halted(e));
        }
        return Wired::Stopped;
    }
    let Prepared {
        node_of,
        jobs,
        atoms: prepared,
        positive,
    } = match probe::phase(1, || prepare(it, ax, all_body, &m)) {
        Ok(p) => p,
        Err(Wired::Stopped) => return latch(&mut it.dt_run, &m),
        Err(w) => return w,
    };
    let n_atoms = it.dt.atoms.len();
    let mem = |bytes: isize| -> bool {
        if bytes >= 0 {
            m.grow(bytes.unsigned_abs())
        } else {
            m.release(bytes.unsigned_abs());
            true
        }
    };
    let grow = |bytes: usize| m.grow(bytes);
    let stopper = || m.stopped();
    // The shared ranges, whose first table the guard admits at the bytes of a new table
    // before it is made. An attempt without jobs makes none.
    let made = jobs.is_empty()
        || probe::phase(2, || {
            if it.dt.ranges().is_none() {
                #[cfg(test)]
                probe::update(|r| r.tables += 1);
                if !m.grow(Ranges::default_bytes()) {
                    return false;
                }
                it.dt.ranges_mut();
            }
            true
        });
    if !made {
        return latch(&mut it.dt_run, &m);
    }
    let mut table = if jobs.is_empty() {
        None
    } else {
        Some(it.dt.ranges_mut())
    };
    if !m.grow(
        prepared
            .len()
            .saturating_mul(std::mem::size_of::<Vec<Clause>>()),
    ) {
        return latch(&mut it.dt_run, &m);
    }
    let mut found: Vec<Vec<Clause>> = Vec::with_capacity(prepared.len());
    #[cfg(test)]
    probe::PHASE.with(|c| c.set(2));
    let (mut max_heads, mut max_body, mut scalar) = (0, 0, 0);
    let mut lazy = Vec::new();
    #[cfg(test)]
    let allow_lazy = !probe::EAGER_ONLY.with(Cell::get);
    #[cfg(not(test))]
    let allow_lazy = true;
    for (i, (j, (heads, body))) in jobs.iter().zip(&prepared).enumerate() {
        max_heads = max_heads.max(heads.len());
        max_body = max_body.max(body.len());
        let c = Component {
            roles: &j.local,
            disjoint: &j.disjoint,
            heads,
            body,
        };
        let ranges = table
            .as_deref_mut()
            .expect("the table of an attempt with jobs");
        let positive_head = positive
            .as_ref()
            .map(|positive| move |i: usize| positive[j.heads[i] as usize]);
        let scalar_role = match j.roles.as_slice() {
            [role] => match &it.roles[*role as usize] {
                RoleName::Data(d)
                    if !matches!(
                        d.as_str(),
                        vocab::OWL_TOP_DATA_PROPERTY | vocab::OWL_BOTTOM_DATA_PROPERTY
                    ) =>
                {
                    Some(d)
                }
                _ => None,
            },
            _ => None,
        };
        let scalar_shape = if allow_lazy && scalar_role.is_some() {
            lazy_scalar(&c, ranges, &m, cap)
        } else {
            None
        };
        if m.latched.get().is_some() {
            return latch(&mut it.dt_run, &m);
        }
        // A shared functional superproperty can connect every pair before any
        // subject has both atoms. Select that job before building the eager graph.
        let dense = if allow_lazy && scalar_shape.is_none() {
            let Some(dense) = large_functional(&c, cap, &m) else {
                return latch(&mut it.dt_run, &m);
            };
            dense
        } else {
            false
        };
        if scalar_shape.is_some() || dense {
            if !m.grow(size_of::<(usize, Option<Scalar>)>() * (lazy.len() + 1)) {
                return latch(&mut it.dt_run, &m);
            }
            lazy.reserve_exact(1);
            lazy.push((
                i,
                scalar_shape.map(|(string_only, maximum)| Scalar {
                    maximum: maximum.map(|k| node_of[j.heads[k] as usize].unwrap()),
                    string_only,
                }),
            ));
            found.push(Vec::new());
            continue;
        }
        let kept_rows = Cell::new(0usize);
        let limits = Limits {
            cap,
            bounds: Bounds::default(),
            stop: &stopper,
            admit_ranges: &grow,
            mem: &mem,
            keep: &|bytes| {
                if !grow(bytes) {
                    return false;
                }
                kept_rows.set(kept_rows.get() + bytes);
                true
            },
        };
        #[cfg(test)]
        let scalar_limits = Limits {
            keep: &|bytes| {
                if probe::ON.with(Cell::get)
                    && let Some(budget) = &budget
                {
                    let (base, scratch) = budget.retained_storage();
                    let current = probe::RowAdmission {
                        base,
                        scratch,
                        ledger: budget.ledger().as_ref().map_or(0, |ledger| ledger.bytes()),
                        peak: budget.peak(),
                        bytes,
                    };
                    probe::update(|r| {
                        if r.scalar_row_admission
                            .is_none_or(|old| current.required() > old.required())
                        {
                            r.scalar_row_admission = Some(current);
                        }
                    });
                }
                (limits.keep)(bytes)
            },
            ..limits
        };
        #[cfg(not(test))]
        let scalar_limits = &limits;
        #[cfg(test)]
        let scalar_limits = &scalar_limits;
        let direct =
            scalar_role.and_then(|_| scalar_clauses(ranges, &c, positive_head, scalar_limits));
        let on_scalar = direct.is_some();
        let outcome = direct.unwrap_or_else(|| {
            positive_head
                .and_then(|positive| ground_clauses(ranges, &c, positive, &limits))
                .unwrap_or_else(|| clauses(ranges, &c, &limits))
        });
        match outcome {
            Outcome::Clauses(cs) => {
                if on_scalar {
                    scalar += 1;
                    if super::tierd_data_diag() {
                        let property = scalar_role.expect("a scalar component's role");
                        eprintln!(
                            "tierd-data: scalar component <{}> wired {} clauses from {} heads and {} body atoms",
                            property.as_str(),
                            cs.len(),
                            heads.len(),
                            body.len(),
                        );
                    }
                }
                found.push(cs);
            }
            Outcome::Declined(Declined::Cap) if allow_lazy => {
                // Only the output was discarded. Interned ranges are still live.
                m.release(kept_rows.get());
                if !m.grow(size_of::<(usize, Option<Scalar>)>() * (lazy.len() + 1)) {
                    return latch(&mut it.dt_run, &m);
                }
                lazy.reserve_exact(1);
                lazy.push((i, None));
                found.push(Vec::new());
            }
            Outcome::Declined(d) => {
                return Wired::Declined(format!(
                    "{d:?} in a component of {} properties, {} heads and {} body atoms{}",
                    j.roles.len(),
                    heads.len(),
                    body.len(),
                    if on_scalar {
                        " on the scalar route"
                    } else {
                        ""
                    },
                ));
            }
            Outcome::Stopped => return latch(&mut it.dt_run, &m),
        }
    }

    if scalar > 0 && m.stopped() {
        return latch(&mut it.dt_run, &m);
    }
    // The clauses enter the axioms while the enumeration's output is live, so their
    // rows and the conjunctions of their heads are admitted first, with the growth of the
    // interner's node table they may cause, and the bytes they keep then pass to the
    // baseline in one step.
    #[cfg(test)]
    let ticks0 = m.ticks.get();
    let published = probe::phase(3, || publish(it, ax, &jobs, &found, &node_of, &m));
    #[cfg(test)]
    probe::update(|r| r.publish_ticks = m.ticks.get().wrapping_sub(ticks0));
    let Some(n_clauses) = published else {
        return latch(&mut it.dt_run, &m);
    };
    let comps = jobs.len();
    if !lazy.is_empty() {
        // A denial of one checker atom also refutes the ontology if a named
        // individual unconditionally has that atom. Discharge this instance at
        // the existing individual, never at a hypothetical class or successor.
        if ax.dl.as_ref().is_some_and(|d| d.root.is_some()) {
            if !m.grow(n_atoms) {
                return latch(&mut it.dt_run, &m);
            }
            let mut denied = vec![false; n_atoms];
            for (job, rows) in jobs.iter().zip(&found) {
                for row in rows {
                    if m.tick() {
                        return latch(&mut it.dt_run, &m);
                    }
                    if let [s] = row.s.as_slice()
                        && row.q.is_empty()
                    {
                        denied[job.heads[*s as usize] as usize] = true;
                    }
                }
            }
            for &(a, b) in &ax.subs {
                if m.tick() {
                    return latch(&mut it.dt_run, &m);
                }
                if matches!(it.nodes[a as usize], Node::Nominal(_))
                    && let Node::DtAtom(id) = it.nodes[b as usize]
                    && denied[id as usize]
                {
                    if super::tierd_data_diag() {
                        eprintln!("tierd-data: an asserted atom has a singleton denial");
                    }
                    if ax.subs.len() == ax.subs.capacity() {
                        if !m.grow((ax.subs.len() + 1) * size_of::<(Ex, Ex)>()) {
                            return latch(&mut it.dt_run, &m);
                        }
                        ax.subs.reserve_exact(1);
                    }
                    ax.subs.push((super::index::TOP, BOTTOM));
                    break;
                }
            }
        }
        let ranges = it.dt.ranges().expect("lazy job ranges");
        let base = size_of::<Theory>()
            + 2 * size_of::<usize>()
            + ranges.bytes()
            + it.nodes.len() * size_of::<(u32, u32)>()
            + lazy.len() * size_of::<LazyJob>();
        if !m.grow(base) {
            return latch(&mut it.dt_run, &m);
        }
        let mut output = Vec::with_capacity(lazy.len());
        let mut posting = vec![(NO_KEY, NO_KEY); it.nodes.len()];
        let mut bytes = base;
        let mut selected = lazy.into_iter().peekable();
        for (i, (job, (heads, body))) in jobs.into_iter().zip(prepared).enumerate() {
            if selected.peek().is_none_or(|&(k, _)| k != i) {
                continue;
            }
            let (_, scalar) = selected.next().unwrap();
            let mut exprs = |ids: &[u32], register: bool| {
                if !m.grow(std::mem::size_of_val(ids)) {
                    return None;
                }
                let mut es = Vec::with_capacity(ids.len());
                for &id in ids {
                    if m.tick() {
                        return None;
                    }
                    if register {
                        posting[node_of[id as usize].unwrap() as usize] =
                            (output.len() as u32, es.len() as u32);
                    }
                    es.push(node_of[id as usize].unwrap());
                }
                Some(es)
            };
            let Some(premises) = exprs(&job.heads, true) else {
                return latch(&mut it.dt_run, &m);
            };
            let Some(conclusions) = exprs(&job.body, false) else {
                return latch(&mut it.dt_run, &m);
            };
            bytes += job.local.capacity() * size_of::<Role>()
                + job.disjoint.capacity() * size_of::<(usize, usize)>()
                + (heads.capacity() + body.capacity()) * size_of::<Atom>()
                + (premises.capacity() + conclusions.capacity()) * size_of::<Ex>();
            for role in &job.local {
                if m.tick() {
                    return latch(&mut it.dt_run, &m);
                }
                bytes += role.supers.capacity() * size_of::<usize>()
                    + role.ranges.capacity() * size_of::<Rid>();
            }
            let memo_words = if scalar.is_none() {
                lazy::MEMO_WORDS
            } else {
                0
            };
            #[cfg(test)]
            let memo_words = if probe::NO_MEMO.with(Cell::get) {
                0
            } else {
                memo_words
            };
            let memo_bytes = memo_words * size_of::<u32>();
            if !m.grow(memo_bytes) {
                return latch(&mut it.dt_run, &m);
            }
            bytes += memo_bytes;
            let memo = parking_lot::RwLock::new(Vec::with_capacity(memo_words));
            output.push(LazyJob {
                memo,
                roles: job.local,
                disjoint: job.disjoint,
                heads,
                body,
                premises,
                conclusions,
                scalar,
            });
        }
        // An eager Horn row can resolve on a previously interned conjunction
        // even if an alternative dominates both unfolded atoms. Register those
        // expressions as individual premises at their original ranks.
        if !Theory::prefixes(&it.nodes, &mut posting, || m.tick()) {
            return latch(&mut it.dt_run, &m);
        }
        if super::tierd_data_diag() {
            eprintln!(
                "tierd-data: {} of {comps} components use local Hyper",
                output.len()
            );
        }
        ax.dl.as_mut().unwrap().theory = Some(Arc::new(Theory {
            jobs: output,
            posting,
            ranges: ranges.clone(),
            bytes,
        }));
    }
    // the bytes the axioms and the interner keep since the attempt began, with the
    // growth of the shared ranges, pass to the baseline
    let Some(after) = held_bytes(it, ax, stat, &m) else {
        return latch(&mut it.dt_run, &m);
    };
    let kept = after.saturating_sub(before);
    #[cfg(test)]
    probe::update(|r| {
        r.excess = kept.saturating_sub(m.guard.borrow().as_ref().map_or(kept, |g| g.bytes()));
    });
    if let Some(g) = m.guard.into_inner()
        && let Err(e) = g.commit_retained(kept)
    {
        if let Some(run) = it.dt_run.as_deref_mut() {
            run.stopped.get_or_insert(halted(e));
        }
        return Wired::Stopped;
    }
    Wired::Added {
        comps,
        scalar,
        heads: max_heads,
        body: max_body,
        clauses: n_clauses,
        atoms: n_atoms,
    }
}

/// The inline row and its two buffers in a checker's problem.
fn property_bytes(role: &Role) -> usize {
    std::mem::size_of::<Prop>()
        .saturating_add(std::mem::size_of_val(role.supers.as_slice()))
        .saturating_add(std::mem::size_of_val(role.ranges.as_slice()))
}

fn role_of(a: Atom) -> usize {
    match a {
        Atom::AtLeast(p, ..) | Atom::AtMost(p, ..) => p,
    }
}

fn with_role(a: Atom, p: usize) -> Atom {
    match a {
        Atom::AtLeast(_, n, x) => Atom::AtLeast(p, n, x),
        Atom::AtMost(_, n, x) => Atom::AtMost(p, n, x),
    }
}

/// The next sorted combination of `c.len()` indices below `n`, `false` after the last.
#[cfg(test)]
fn next_combination(c: &mut [usize], n: usize) -> bool {
    let k = c.len();
    let mut i = k;
    while i > 0 {
        i -= 1;
        if c[i] < n - k + i {
            c[i] += 1;
            for j in i + 1..k {
                c[j] = c[j - 1] + 1;
            }
            return true;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{DataRange, Datatype, Literal};
    use crate::vocab;
    use std::cell::Cell;
    use std::collections::BTreeSet;

    fn xsd(l: &str) -> String {
        format!("{}{l}", vocab::XSD)
    }

    /// A test value: its literal and the test ranges that hold it.
    #[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
    enum V {
        Bool(bool),
        Int(i64),
        Str(u8),
    }

    impl V {
        fn lit(self) -> Literal {
            match self {
                V::Bool(b) => Literal::typed(b.to_string(), &xsd("boolean")),
                V::Int(i) => Literal::typed(i.to_string(), &xsd("integer")),
                V::Str(i) => Literal::typed(format!("s{i}"), &xsd("string")),
            }
        }
    }

    /// A range of the tests, which the oracle reads apart from the checker.
    #[derive(Clone, Debug)]
    enum R {
        Full,
        Boolean,
        Integer,
        Str,
        One(Vec<V>),
        Not(Box<R>),
    }

    impl R {
        fn named_values(&self) -> &[V] {
            match self {
                R::One(values) => values,
                R::Not(range) => range.named_values(),
                _ => &[],
            }
        }

        fn holds(&self, v: V) -> bool {
            match self {
                R::Full => true,
                R::Boolean => matches!(v, V::Bool(_)),
                R::Integer => matches!(v, V::Int(_)),
                R::Str => matches!(v, V::Str(_)),
                R::One(vs) => vs.contains(&v),
                R::Not(r) => !r.holds(v),
            }
        }
        fn data(&self) -> DataRange {
            match self {
                R::Full => DataRange::Datatype(Datatype::new(vocab::RDFS_LITERAL)),
                R::Boolean => DataRange::Datatype(Datatype::new(xsd("boolean"))),
                R::Integer => DataRange::Datatype(Datatype::new(xsd("integer"))),
                R::Str => DataRange::Datatype(Datatype::new(xsd("string"))),
                R::One(vs) => DataRange::OneOf(vs.iter().map(|v| v.lit()).collect()),
                R::Not(r) => DataRange::ComplementOf(Box::new(r.data())),
            }
        }
    }

    /// A test atom over a role index.
    #[derive(Clone, Debug)]
    struct A {
        at_least: bool,
        role: usize,
        n: u64,
        range: R,
    }

    impl A {
        fn holds(&self, vals: &[Vec<V>]) -> bool {
            let c = vals[self.role]
                .iter()
                .filter(|&&v| self.range.holds(v))
                .count() as u64;
            if self.at_least {
                c >= self.n
            } else {
                c <= self.n
            }
        }
    }

    struct Case {
        roles: Vec<Role>,
        ranges: Vec<Vec<R>>,
        disjoint: Vec<(usize, usize)>,
        heads: Vec<A>,
        body: Vec<A>,
    }

    fn atom(r: &mut Ranges, a: &A) -> Atom {
        let x = r.of(&a.range.data()).unwrap();
        if a.at_least {
            Atom::AtLeast(a.role, a.n, x)
        } else {
            Atom::AtMost(a.role, a.n, x)
        }
    }

    fn free() -> Limits<'static> {
        Limits {
            cap: CAP,
            bounds: Bounds::default(),
            stop: &|| false,
            admit_ranges: &|_| true,
            mem: &|_| true,
            keep: &|_| true,
        }
    }

    type Built = (Ranges, Vec<Role>, Vec<Atom>, Vec<Atom>);

    fn build(c: &Case) -> Built {
        let mut r = Ranges::new();
        let mut roles = c.roles.clone();
        for (i, rs) in c.ranges.iter().enumerate() {
            roles[i].ranges = rs.iter().map(|x| r.of(&x.data()).unwrap()).collect();
        }
        let heads: Vec<Atom> = c.heads.iter().map(|a| atom(&mut r, a)).collect();
        let body: Vec<Atom> = c.body.iter().map(|a| atom(&mut r, a)).collect();
        (r, roles, heads, body)
    }

    fn run_case(c: &Case, l: &Limits<'_>) -> Outcome {
        let (mut r, roles, heads, body) = build(c);
        let comp = Component {
            roles: &roles,
            disjoint: &c.disjoint,
            heads: &heads,
            body: &body,
        };
        clauses(&mut r, &comp, l)
    }

    /// Include every value named by a range and both Booleans. The fresh integers and
    /// strings represent the other members of those types for the bounded test cases.
    fn universe(c: &Case, fresh_per_type: usize) -> Vec<V> {
        let named: BTreeSet<_> = c
            .ranges
            .iter()
            .flatten()
            .chain(c.heads.iter().chain(&c.body).map(|a| &a.range))
            .flat_map(R::named_values)
            .copied()
            .chain([V::Bool(true), V::Bool(false)])
            .collect();
        named
            .iter()
            .copied()
            .chain(
                (100..)
                    .map(V::Int)
                    .filter(|v| !named.contains(v))
                    .take(fresh_per_type),
            )
            .chain(
                (0..=u8::MAX)
                    .map(V::Str)
                    .filter(|v| !named.contains(v))
                    .take(fresh_per_type),
            )
            .collect()
    }

    /// Every truth vector over heads and then body atoms that some element realizes,
    /// by brute force over the value sets of each role in the universe.
    fn realized(c: &Case, fresh_per_type: usize) -> BTreeSet<u64> {
        let u = universe(c, fresh_per_type);
        let nr = c.roles.len();
        let bits = u.len() * nr;
        assert!(bits <= 20, "oracle universe too large");
        let mut out = BTreeSet::new();
        'model: for m in 0u64..(1 << bits) {
            let vals: Vec<Vec<V>> = (0..nr)
                .map(|r| {
                    (0..u.len())
                        .filter(|&i| m & (1 << (r * u.len() + i)) != 0)
                        .map(|i| u[i])
                        .collect()
                })
                .collect();
            for (r, role) in c.roles.iter().enumerate() {
                if role.functional && vals[r].len() > 1 {
                    continue 'model;
                }
                for &sp in &role.supers {
                    if !vals[r].iter().all(|v| vals[sp].contains(v)) {
                        continue 'model;
                    }
                }
                for x in &c.ranges[r] {
                    if !vals[r].iter().all(|&v| x.holds(v)) {
                        continue 'model;
                    }
                }
            }
            for &(a, b) in &c.disjoint {
                if vals[a].iter().any(|v| vals[b].contains(v)) {
                    continue 'model;
                }
            }
            let mut t = 0u64;
            for (i, a) in c.heads.iter().chain(&c.body).enumerate() {
                if a.holds(&vals) {
                    t |= 1 << i;
                }
            }
            out.insert(t);
        }
        out
    }

    /// The most distinct values that an element of a case needs: for each role the largest
    /// count that an atom asks of it when it holds, `n` for a minimum and `n + 1` for a
    /// maximum that fails, summed over the roles. An element that realizes a truth vector
    /// keeps a witness for each count and nothing else, so a universe with that many fresh
    /// values of each kind realizes every vector that some element realizes.
    fn demand(c: &Case) -> u64 {
        (0..c.roles.len())
            .map(|r| {
                c.heads
                    .iter()
                    .chain(&c.body)
                    .filter(|a| a.role == r)
                    .map(|a| if a.at_least { a.n } else { a.n + 1 })
                    .max()
                    .unwrap_or(0)
            })
            .sum()
    }

    /// Asserts that the clauses reject every and only the unrealizable pairs of a set of
    /// heads held and a set of body atoms not held, and that no clause subsumes another.
    fn differential(c: &Case) {
        let Outcome::Clauses(cl) = run_case(c, &free()) else {
            panic!("the enumeration declined");
        };
        if let Err(e) = agrees(c, &cl) {
            panic!("{e}");
        }
    }

    /// Whether the clauses reject every and only the unrealizable pairs, as
    /// [`differential`] asserts, with the first pair that disagrees.
    fn agrees(c: &Case, cl: &[Clause]) -> Result<(), String> {
        agrees_on_sources(c, cl, u64::MAX)
    }

    fn agrees_on_sources(c: &Case, cl: &[Clause], sources: u64) -> Result<(), String> {
        let k = if c.roles.len() >= 3 { 1 } else { 2 };
        let real = realized(c, k);
        let (_, _, heads, body) = build(c);
        let (nh, nb) = (c.heads.len(), c.body.len());
        for h in 0u64..(1 << nh) {
            if h & !sources != 0 {
                continue;
            }
            for f in 0u64..(1 << nb) {
                // a context that holds an atom does not miss it
                let clash = (0..nh).any(|i| {
                    h & (1 << i) != 0 && (0..nb).any(|j| f & (1 << j) != 0 && heads[i] == body[j])
                });
                if clash {
                    continue;
                }
                let need = h;
                let forbid = f << nh;
                let sat = real.iter().any(|&t| t & need == need && t & forbid == 0);
                let rejected = cl.iter().any(|k| {
                    k.s.iter().all(|&i| h & (1 << i) != 0) && k.q.iter().all(|&j| f & (1 << j) != 0)
                });
                if rejected == sat {
                    return Err(format!("heads {h:b} body-false {f:b}: clauses {cl:?}"));
                }
            }
        }
        for (i, a) in cl.iter().enumerate() {
            for (j, b) in cl.iter().enumerate() {
                let sub = |x: &[u32], y: &[u32]| x.iter().all(|v| y.contains(v));
                assert!(
                    i == j || !(sub(&a.s, &b.s) && sub(&a.q, &b.q)),
                    "{a:?} subsumes {b:?}"
                );
            }
        }
        Ok(())
    }

    fn some(role: usize, range: R) -> A {
        A {
            at_least: true,
            role,
            n: 1,
            range,
        }
    }

    fn min(role: usize, n: u64, range: R) -> A {
        A {
            at_least: true,
            role,
            n,
            range,
        }
    }

    fn max(role: usize, n: u64, range: R) -> A {
        A {
            at_least: false,
            role,
            n,
            range,
        }
    }

    fn value(role: usize, v: V) -> A {
        some(role, R::One(vec![v]))
    }

    fn plain(n: usize) -> Vec<Role> {
        vec![Role::default(); n]
    }

    /// A functional superproperty and two subproperties that need the same value: one
    /// element holds both, until the subproperties are disjoint. Two lexical forms of
    /// one integer are one value.
    #[test]
    fn a_functional_superproperty_and_disjoint_subproperties() {
        let mut roles = plain(3);
        roles[2].functional = true;
        roles[0].supers = vec![2];
        roles[1].supers = vec![2];
        let one = V::Int(1);
        let mut c = Case {
            roles,
            ranges: vec![vec![], vec![], vec![]],
            disjoint: vec![],
            heads: vec![value(0, one), value(1, one)],
            body: vec![],
        };
        assert_eq!(run_case(&c, &free()), Outcome::Clauses(vec![]));
        differential(&c);
        c.disjoint = vec![(0, 1)];
        let conflict = Clause {
            s: vec![0, 1],
            q: vec![],
        };
        assert_eq!(
            run_case(&c, &free()),
            Outcome::Clauses(vec![conflict.clone()])
        );
        differential(&c);
        // `"01"^^xsd:integer` is the value of `"1"^^xsd:integer`
        let mut r = Ranges::new();
        let lex =
            |s: &str| DataRange::OneOf([Literal::typed(s, &xsd("integer"))].into_iter().collect());
        let a = r.of(&lex("1")).unwrap();
        let b = r.of(&lex("01")).unwrap();
        let roles = c.roles.clone();
        let heads = [Atom::AtLeast(0, 1, a), Atom::AtLeast(1, 1, b)];
        let comp = Component {
            roles: &roles,
            disjoint: &c.disjoint,
            heads: &heads,
            body: &[],
        };
        assert_eq!(
            clauses(&mut r, &comp, &free()),
            Outcome::Clauses(vec![conflict])
        );
        // without the disjointness one value serves both, and distinct values conflict
        let comp = Component {
            roles: &roles,
            disjoint: &[],
            heads: &heads,
            body: &[],
        };
        assert_eq!(clauses(&mut r, &comp, &free()), Outcome::Clauses(vec![]));
        c.disjoint = vec![];
        c.heads = vec![value(0, one), value(1, V::Int(2))];
        assert_eq!(
            run_case(&c, &free()),
            Outcome::Clauses(vec![Clause {
                s: vec![0, 1],
                q: vec![],
            }])
        );
    }

    /// A property disjoint from itself is empty.
    #[test]
    fn a_property_disjoint_from_itself_is_empty() {
        let c = Case {
            roles: plain(1),
            ranges: vec![vec![]],
            disjoint: vec![(0, 0)],
            heads: vec![some(0, R::Full), max(0, 0, R::Full)],
            body: vec![some(0, R::Integer)],
        };
        let Outcome::Clauses(cl) = run_case(&c, &free()) else {
            panic!()
        };
        assert!(cl.contains(&Clause {
            s: vec![0],
            q: vec![]
        }));
        differential(&c);
    }

    /// An empty intersection of facets: the existential conflicts, the universal holds
    /// with no value, and so does an exact zero.
    #[test]
    fn an_empty_range_intersection() {
        let mut roles = plain(1);
        roles[0].functional = false;
        let c = Case {
            roles,
            ranges: vec![vec![R::One(vec![V::Int(1)])]],
            disjoint: vec![],
            heads: vec![
                some(0, R::One(vec![V::Int(2)])),
                // `∀d.{2}` is `≤0 d.¬{2}`
                max(0, 0, R::Not(Box::new(R::One(vec![V::Int(2)])))),
                max(0, 0, R::Full),
            ],
            body: vec![some(0, R::Integer)],
        };
        let Outcome::Clauses(cl) = run_case(&c, &free()) else {
            panic!()
        };
        assert!(cl.contains(&Clause {
            s: vec![0],
            q: vec![]
        }));
        assert!(!cl.iter().any(|k| k.q.is_empty() && !k.s.contains(&0)));
        differential(&c);
    }

    /// Non-unit premises: with `d` functional, `∃d.{1}` and `∃d.{2}` conflict.
    #[test]
    fn two_values_of_a_functional_property() {
        let mut roles = plain(1);
        roles[0].functional = true;
        let c = Case {
            roles,
            ranges: vec![vec![]],
            disjoint: vec![],
            heads: vec![value(0, V::Int(1)), value(0, V::Int(2))],
            body: vec![],
        };
        assert_eq!(
            run_case(&c, &free()),
            Outcome::Clauses(vec![Clause {
                s: vec![0, 1],
                q: vec![]
            }])
        );
        differential(&c);
    }

    /// A cover: a boolean value is true or false, and so is a functional property's
    /// value in `{1, 2}`; incomparable minimal pairs are both kept.
    #[test]
    fn covers_and_incomparable_pairs() {
        let c = Case {
            roles: plain(1),
            ranges: vec![vec![]],
            disjoint: vec![],
            heads: vec![some(0, R::Boolean), some(0, R::One(vec![V::Bool(true)]))],
            body: vec![
                value(0, V::Bool(true)),
                value(0, V::Bool(false)),
                some(0, R::Boolean),
            ],
        };
        let Outcome::Clauses(cl) = run_case(&c, &free()) else {
            panic!()
        };
        assert!(cl.contains(&Clause {
            s: vec![0],
            q: vec![0, 1]
        }));
        // the body atom that is head 1 itself is no candidate
        assert!(cl.contains(&Clause {
            s: vec![1],
            q: vec![2]
        }));
        differential(&c);
        // the oracle notices each clause that goes missing
        for i in 0..cl.len() {
            let mut fewer = cl.clone();
            fewer.remove(i);
            assert!(agrees(&c, &fewer).is_err(), "without {:?}", cl[i]);
        }
    }

    /// Counting: three integers in `{1, 2}` conflict, a maximum on the left is a body
    /// atom whose negation is a minimum, and a maximum of `u32::MAX` negates in `u64`.
    #[test]
    fn counts_and_large_maximums() {
        let pair = || R::One(vec![V::Int(1), V::Int(2)]);
        let c = Case {
            roles: plain(1),
            ranges: vec![vec![]],
            disjoint: vec![],
            heads: vec![min(0, 3, pair()), min(0, 2, pair())],
            body: vec![max(0, 1, pair()), value(0, V::Int(1))],
        };
        let Outcome::Clauses(cl) = run_case(&c, &free()) else {
            panic!()
        };
        assert!(cl.contains(&Clause {
            s: vec![0],
            q: vec![]
        }));
        differential(&c);
        let mut r = Ranges::new();
        let big = [Atom::AtMost(0, u64::from(u32::MAX), Ranges::FULL)];
        let roles = plain(1);
        let comp = Component {
            roles: &roles,
            disjoint: &[],
            heads: &[],
            body: &big,
        };
        assert_eq!(clauses(&mut r, &comp, &free()), Outcome::Clauses(vec![]));
        let past = [Atom::AtMost(0, u64::MAX, Ranges::FULL)];
        let comp = Component {
            roles: &roles,
            disjoint: &[],
            heads: &[],
            body: &past,
        };
        assert_eq!(
            clauses(&mut r, &comp, &free()),
            Outcome::Declined(Declined::Negation)
        );
    }

    /// The cap bounds the visits themselves, the stop is never a decline, and a refused
    /// admission is a stop.
    #[test]
    fn declines_and_stops_are_apart() {
        let heads: Vec<A> = (0..12).map(|i| value(0, V::Int(i))).collect();
        let c = Case {
            roles: plain(1),
            ranges: vec![vec![]],
            disjoint: vec![],
            heads,
            body: vec![],
        };
        // twelve values that share no link take one check each
        let mut l = free();
        l.cap = 100;
        assert_eq!(run_case(&c, &l), Outcome::Clauses(Vec::new()));
        // under a functional property every pair is a conflict, whose sets pass the cap
        let mut functional = plain(1);
        functional[0].functional = true;
        let f = Case {
            roles: functional,
            ranges: vec![vec![]],
            disjoint: vec![],
            heads: c.heads.clone(),
            body: vec![],
        };
        assert_eq!(run_case(&f, &l), Outcome::Declined(Declined::Cap));
        let calls = Cell::new(0);
        let stop = || {
            calls.set(calls.get() + 1);
            calls.get() > 2
        };
        let l = Limits {
            stop: &stop,
            ..free()
        };
        assert_eq!(run_case(&c, &l), Outcome::Stopped);
        let held = Cell::new(0isize);
        let mem = |d: isize| {
            held.set(held.get() + d);
            held.get() < 64
        };
        let l = Limits {
            mem: &mem,
            ..free()
        };
        assert_eq!(run_case(&c, &l), Outcome::Stopped);
        // the temporary bytes are released on every exit
        let held = Cell::new(0isize);
        let mem = |d: isize| {
            held.set(held.get() + d);
            true
        };
        let mut roles = plain(1);
        roles[0].functional = true;
        let c = Case { roles, ..c };
        let l = Limits {
            mem: &mem,
            ..free()
        };
        assert!(matches!(run_case(&c, &l), Outcome::Clauses(_)));
        assert_eq!(held.get(), 0);
        let l = Limits {
            mem: &mem,
            cap: 20,
            ..free()
        };
        assert_eq!(run_case(&c, &l), Outcome::Declined(Declined::Cap));
        assert_eq!(held.get(), 0);
    }

    /// Every head is checked and the link of every pair of elements is read, so a
    /// component with more heads than the cap, or more pairs than [`LINKS`] times the cap,
    /// declines before any check, while one at the cap starts the enumeration. Sixteen
    /// heads, which the enumeration of every set of heads declined, start it.
    #[test]
    fn a_component_whose_least_work_passes_the_cap_declines_at_once() {
        for (n, cap, at_once) in [
            (16, CAP, false),
            (5, 4, true),
            (5, 5, false),
            (80, 99, true),
            (80, 100, false),
        ] {
            let heads: Vec<A> = (0..n).map(|i| value(0, V::Int(i))).collect();
            let c = Case {
                roles: plain(1),
                ranges: vec![vec![]],
                disjoint: vec![],
                heads,
                body: vec![],
            };
            let polls = Cell::new(0usize);
            let stop = || {
                polls.set(polls.get() + 1);
                false
            };
            let admitted = Cell::new(0usize);
            let mem = |_: isize| {
                admitted.set(admitted.get() + 1);
                true
            };
            let l = Limits {
                cap,
                stop: &stop,
                mem: &mem,
                ..free()
            };
            let out = run_case(&c, &l);
            if at_once {
                assert_eq!(out, Outcome::Declined(Declined::Cap), "{n} heads");
                assert_eq!((polls.get(), admitted.get()), (1, 0), "{n} heads");
            } else {
                assert!(admitted.get() > 0, "{n} heads: {out:?}");
            }
        }
    }

    #[test]
    fn a_stop_during_the_scan_of_disjoint_pairs_releases_what_the_check_admitted() {
        // two atoms, whose work stays below one poll, and many disjoint pairs, whose scan
        // in the first check polls the stop
        let c = Case {
            roles: plain(2),
            ranges: vec![vec![], vec![]],
            disjoint: vec![(0, 1); 4 * POLL],
            heads: vec![value(0, V::Int(1)), value(1, V::Int(2))],
            body: vec![],
        };
        let polls = Cell::new(0usize);
        // the first poll is the enumeration's own, before any check
        let stop = || {
            polls.set(polls.get() + 1);
            polls.get() > 1
        };
        let (net, most) = (Cell::new(0isize), Cell::new(0isize));
        let mem = |b: isize| {
            net.set(net.get() + b);
            most.set(most.get().max(net.get()));
            true
        };
        let l = Limits {
            stop: &stop,
            mem: &mem,
            ..free()
        };
        let out = run_case(&c, &l);
        assert_eq!(out, Outcome::Stopped);
        assert_eq!(polls.get(), 2, "the scan's first poll stops it");
        assert!(most.get() > 0);
        assert_eq!(net.get(), 0, "every admitted byte is released");
    }

    /// The polled sort orders and deduplicates as the library does, steps the meter at
    /// least once for each item of a long list, and ends at the first poll that stops.
    #[test]
    fn the_polled_sort_matches_the_library_sort_and_ends_on_a_stop() {
        let stop = super::super::dtcheck::atoms::Stop::default();
        let meter = || Meter {
            guard: std::cell::RefCell::new(None),
            stop: &stop,
            latched: Cell::new(None),
            ticks: Cell::new(0),
        };
        let mut seed = 0x2545_f491_4f6c_dd1du64;
        let mut next = |m: u64| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed % m) as usize
        };
        probe::reset();
        for len in [0, 1, 7, POLL, POLL + 1, 1000, 5000] {
            for dedup in [false, true] {
                let mut v: Vec<(usize, usize)> = (0..len).map(|_| (next(40), next(40))).collect();
                let mut want = v.clone();
                want.sort_unstable();
                if dedup {
                    want.dedup();
                }
                let m = meter();
                assert!(sort_polled(&mut v, dedup, &m), "{len} {dedup}");
                assert_eq!(v, want, "{len} {dedup}");
                if len > POLL {
                    assert!(m.ticks.get() >= len, "{} steps for {len}", m.ticks.get());
                }
            }
        }
        // the first poll stops the sort of a long list
        probe::reset();
        probe::STOP.with(|c| c.set(Some(1)));
        let mut v: Vec<usize> = (0..5000).map(|_| next(1000)).collect();
        let m = meter();
        assert!(!sort_polled(&mut v, true, &m));
        assert_eq!(m.ticks.get(), POLL);
        probe::reset();
    }

    #[test]
    fn ground_clauses_match_generic_clauses_and_the_oracle() {
        let mut seed = 0x61db_7fb1_af95_8851u64;
        let mut next = |n: usize| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed % n as u64) as usize
        };
        let vals = [V::Bool(true), V::Bool(false), V::Int(1), V::Int(2)];
        for _ in 0..100 {
            let mut roles = plain(2);
            if next(2) == 0 {
                roles[0].supers = vec![1];
            }
            for role in &mut roles {
                role.functional = next(3) == 0;
            }
            let ranges = (0..2)
                .map(|_| match next(3) {
                    0 => vec![R::Boolean],
                    1 => vec![R::Integer],
                    _ => vec![],
                })
                .collect();
            let disjoint = if next(3) == 0 {
                vec![(next(2), next(2))]
            } else {
                vec![]
            };
            let query = some(1, R::Boolean);
            let c = Case {
                roles,
                ranges,
                disjoint,
                heads: vec![
                    value(0, vals[next(4)]),
                    value(1, vals[next(4)]),
                    max(next(2), 0, R::One(vec![vals[next(4)]])),
                    query.clone(),
                ],
                body: vec![query, some(0, R::Full), value(next(2), vals[next(4)])],
            };
            let (mut r, roles, heads, body) = build(&c);
            let component = Component {
                roles: &roles,
                disjoint: &c.disjoint,
                heads: &heads,
                body: &body,
            };
            let Outcome::Clauses(generic) = clauses(&mut r, &component, &free()) else {
                panic!("generic checker declined");
            };
            let Some(Outcome::Clauses(ground)) =
                ground_clauses(&mut r, &component, |i| i != 3, &free())
            else {
                panic!("ground checker declined");
            };
            let sources = 0b0111;
            agrees_on_sources(&c, &generic, sources).unwrap();
            agrees_on_sources(&c, &ground, sources).unwrap();
            assert!(ground_clauses(&mut r, &component, |_| true, &free()).is_none());
        }
    }

    /// The duals that a rooted attempt now takes for a universal and a maximum in a
    /// negative position (roadmap item 1599), `∃d.¬R` and `≥(n+1) d.R`, are positive
    /// at-least atoms that need no single value, so the generator for singleton values
    /// declines a component that holds one and the enumeration takes it. Under a
    /// functional property the enumeration finds the conflict of the one asserted value
    /// within `R` with `∃d.¬R`, and the conflict of `≥2 d.R` alone, which the generator
    /// would miss.
    #[test]
    fn the_singleton_generator_leaves_the_duals_of_rooted_constructs_to_the_enumeration() {
        let mut functional = plain(1);
        functional[0].functional = true;
        for (dual, want) in [
            (some(0, R::Not(Box::new(R::Integer))), vec![0, 1]),
            (min(0, 2, R::Integer), vec![1]),
        ] {
            let c = Case {
                roles: functional.clone(),
                ranges: vec![vec![]],
                disjoint: vec![],
                heads: vec![value(0, V::Int(1)), dual],
                body: vec![],
            };
            let (mut r, roles, heads, body) = build(&c);
            let component = Component {
                roles: &roles,
                disjoint: &c.disjoint,
                heads: &heads,
                body: &body,
            };
            assert_eq!(ground_clauses(&mut r, &component, |_| true, &free()), None);
            let Outcome::Clauses(cs) = clauses(&mut r, &component, &free()) else {
                panic!("the enumeration declined");
            };
            assert!(cs.contains(&Clause { s: want, q: vec![] }), "{cs:?}");
            agrees_on_sources(&c, &cs, 0b11).unwrap();
        }
    }

    #[test]
    fn ground_clause_work_memory_and_cancellation_are_bounded() {
        let mut roles = plain(1);
        roles[0].functional = true;
        let c = Case {
            roles,
            ranges: vec![vec![]],
            disjoint: vec![],
            heads: (0..32).map(|v| value(0, V::Int(v))).collect(),
            body: vec![],
        };
        let (mut r, roles, heads, body) = build(&c);
        let component = Component {
            roles: &roles,
            disjoint: &c.disjoint,
            heads: &heads,
            body: &body,
        };
        // the enumeration over connected sets of atoms (roadmap item 1388) takes the 32
        // atoms of one property too, and it gives the ground checker's clauses
        let enumerated = clauses(&mut r, &component, &free());
        let ground = ground_clauses(&mut r, &component, |_| true, &free());
        assert_eq!(ground.as_ref(), Some(&enumerated));
        let Some(Outcome::Clauses(ground)) = ground else {
            panic!("ground checker declined");
        };
        assert_eq!(ground.len(), 32 * 31 / 2);
        let cap = Limits { cap: 128, ..free() };
        assert_eq!(
            ground_clauses(&mut r, &component, |_| true, &cap),
            Some(Outcome::Declined(Declined::Cap))
        );
        let kept = Cell::new(0);
        let keep = |_| {
            kept.set(kept.get() + 1);
            kept.get() < 5
        };
        let mem = Limits {
            keep: &keep,
            ..free()
        };
        assert_eq!(
            ground_clauses(&mut r, &component, |_| true, &mem),
            Some(Outcome::Stopped)
        );
        assert_eq!(kept.get(), 5);
        let polls = Cell::new(0);
        let stop = || {
            polls.set(polls.get() + 1);
            polls.get() == 3
        };
        let limits = Limits {
            stop: &stop,
            ..free()
        };
        assert_eq!(
            ground_clauses(&mut r, &component, |_| true, &limits),
            Some(Outcome::Stopped)
        );
        assert_eq!(polls.get(), 3);
    }

    fn scalar_case(k: u8, maximum: bool) -> Case {
        let mut heads: Vec<_> = (0..k).map(|i| value(0, V::Str(i))).collect();
        heads.push(some(0, R::Full));
        if maximum {
            heads.push(max(0, 1, R::Full));
        }
        Case {
            roles: plain(1),
            ranges: vec![vec![R::Str]],
            disjoint: vec![],
            heads,
            body: vec![some(0, R::Full)],
        }
    }

    fn scope<'a>(
        c: &'a Case,
        roles: &'a [Role],
        heads: &'a [Atom],
        body: &'a [Atom],
    ) -> Component<'a> {
        Component {
            roles,
            disjoint: &c.disjoint,
            heads,
            body,
        }
    }

    #[test]
    fn scalar_ground_dispatch_crosses_the_stock_cap_at_180_points() {
        let wide = Limits {
            cap: usize::MAX,
            ..free()
        };
        for (k, old_work) in [
            (4, 58),
            (179, 65_158),
            (180, 65_882),
            (207, 86_942),
            (216, 94_610),
        ] {
            let n = usize::from(k);
            let c = scalar_case(k, false);
            let (mut r, roles, heads, body) = build(&c);
            let component = scope(&c, &roles, &heads, &body);
            let positive = |i| i < n;
            let want = Outcome::Clauses(
                (0..u32::from(k))
                    .map(|i| Clause {
                        s: vec![i],
                        q: vec![0],
                    })
                    .collect(),
            );
            probe::reset();
            assert_eq!(ground_work(n, n, n + 1, true, 1), Some(old_work));
            assert_eq!(
                ground_clauses(&mut r, &component, positive, &wide).as_ref(),
                Some(&want)
            );
            assert_eq!(probe::REPORT.with(Cell::get).ground_work, old_work);
            let direct = scalar_clauses(&r, &component, Some(positive), &free());
            let eager = ground_clauses(&mut r, &component, positive, &free());
            if old_work <= CAP {
                assert_eq!(direct, None);
                assert_eq!(eager, Some(want));
                assert_eq!(probe::REPORT.with(Cell::get).scalar, 0);
            } else {
                assert_eq!(eager, Some(Outcome::Declined(Declined::Cap)));
                assert_eq!(probe::REPORT.with(Cell::get).ground_work, CAP);
                assert_eq!(direct, Some(want));
                let report = probe::REPORT.with(Cell::get);
                assert_eq!((report.scalar, report.scalar_work), (1, 3 * (n + 1)));
            }
        }
    }

    #[test]
    fn scalar_connected_dispatch_crosses_the_stock_cap_with_an_explicit_maximum() {
        assert_eq!(connected_work(160, true, true, true), Some(65_364));
        assert_eq!(connected_work(161, true, true, true), Some(66_175));
        assert_eq!(connected_work(214, true, true, true), Some(116_313));
        for k in [160, 161, 214] {
            let n = usize::from(k);
            let c = scalar_case(k, true);
            let (mut r, roles, heads, body) = build(&c);
            let component = scope(&c, &roles, &heads, &body);
            let positive = |_| true;
            probe::reset();
            assert!(fits_entry(&component, &free()));
            let direct = scalar_clauses(&r, &component, Some(positive), &free());
            if k == 160 {
                assert_eq!(direct, None);
                continue;
            }
            let Some(Outcome::Clauses(rows)) = direct else {
                panic!("expected scalar clauses for {k} points: {direct:?}");
            };
            assert_eq!(rows.len(), n + n * (n - 1) / 2);
            assert_eq!(
                rows[0],
                Clause {
                    s: vec![0],
                    q: vec![0]
                }
            );
            assert_eq!(
                rows[n],
                Clause {
                    s: vec![0, 1, u32::from(k) + 1],
                    q: vec![]
                }
            );
            let report = probe::REPORT.with(Cell::get);
            assert_eq!(report.scalar, 1);
            assert_eq!(report.scalar_work, 3 * (n + 2) + n + n * (n - 1) / 2);
            if k == 214 {
                assert_eq!(ground_clauses(&mut r, &component, positive, &free()), None);
                assert_eq!(
                    clauses(&mut r, &component, &free()),
                    Outcome::Declined(Declined::Cap)
                );
                let report = probe::REPORT.with(Cell::get);
                assert_eq!(
                    (report.connected_work, report.connected_width),
                    (CAP + 1, 3)
                );
                assert!(
                    report.connected_solves > 1_288 && report.connected_solves < CAP,
                    "{report:?}"
                );
            }
        }
    }

    fn permute<T>(items: &mut [T], at: usize, f: &mut impl FnMut(&[T])) {
        if at == items.len() {
            f(items);
        }
        for i in at..items.len() {
            items.swap(at, i);
            permute(items, at + 1, f);
            items.swap(at, i);
        }
    }

    #[test]
    fn scalar_grammar_matches_the_ordered_eager_rows_and_value_sets() {
        probe::reset();
        probe::SCALAR.with(|s| s.set(Some(true)));
        let values = [V::Str(0), V::Str(1), V::Int(1)];
        let (mut implications, mut denials, mut triples) = (0, 0, 0);
        for range in [R::Full, R::Str] {
            for mask in 0..1 << values.len() {
                let points = || {
                    values
                        .iter()
                        .enumerate()
                        .filter(|(i, _)| mask & (1 << i) != 0)
                        .map(|(_, &v)| value(0, v))
                        .collect::<Vec<_>>()
                };
                for (query, exists) in [(false, false), (false, true), (true, true)] {
                    for maximum in [false, true] {
                        let mut source = points();
                        if exists {
                            source.push(some(0, R::Full));
                        }
                        if maximum {
                            source.push(max(0, 1, R::Full));
                        }
                        permute(&mut source, 0, &mut |order| {
                            let c = Case {
                                roles: plain(1),
                                ranges: vec![vec![range.clone()]],
                                disjoint: vec![],
                                heads: order.to_vec(),
                                body: if query {
                                    vec![some(0, R::Full)]
                                } else {
                                    vec![]
                                },
                            };
                            let (mut r, roles, heads, body) = build(&c);
                            let component = scope(&c, &roles, &heads, &body);
                            let no_ground = None::<fn(usize) -> bool>;
                            let Some(Outcome::Clauses(rows)) =
                                scalar_clauses(&r, &component, no_ground, &free())
                            else {
                                panic!("failed to qualify {:?}", c.heads);
                            };
                            let Outcome::Clauses(eager) = clauses(&mut r, &component, &free())
                            else {
                                panic!("eager declined {:?}", c.heads);
                            };
                            assert_eq!(rows, eager, "ordered rows for {:?}", c.heads);
                            let Outcome::Clauses(exhaustive) =
                                clauses_exhaustive(&mut r, &component, &free())
                            else {
                                panic!("exhaustive declined {:?}", c.heads);
                            };
                            let keys = |rows: Vec<Clause>| {
                                rows.into_iter()
                                    .map(|c| (c.s, c.q))
                                    .collect::<BTreeSet<_>>()
                            };
                            assert_eq!(keys(rows.clone()), keys(exhaustive));
                            agrees(&c, &rows).unwrap();
                            for row in rows {
                                match (row.s.len(), row.q.len()) {
                                    (1, 1) => implications += 1,
                                    (1, 0) => denials += 1,
                                    (3, 0) => triples += 1,
                                    _ => panic!("unexpected row {row:?}"),
                                }
                            }
                        });
                    }
                }
            }
        }
        assert!(implications > 0 && denials > 0 && triples > 0);
        probe::reset();
    }

    #[test]
    fn scalar_qualification_keeps_other_component_shapes_eager() {
        probe::reset();
        probe::SCALAR.with(|s| s.set(Some(true)));
        for case in 0..9 {
            let mut c = scalar_case(3, true);
            match case {
                0 => c.roles[0].functional = true,
                1 => c.disjoint.push((0, 0)),
                2 => c.ranges[0] = vec![R::Str, R::Full],
                3 => c.ranges[0] = vec![R::Boolean],
                4 => c.body.push(some(0, R::Str)),
                5 => c.heads.push(max(0, 0, R::Full)),
                6 => c.heads.push(some(0, R::Str)),
                7 => c.heads.push(value(0, V::Bool(true))),
                8 => {
                    c.roles.push(Role::default());
                    c.ranges.push(vec![]);
                    c.roles[0].supers.push(1);
                }
                _ => unreachable!(),
            }
            let (mut r, roles, heads, body) = build(&c);
            let component = scope(&c, &roles, &heads, &body);
            assert_eq!(
                scalar_clauses(&r, &component, None::<fn(usize) -> bool>, &free()),
                None,
                "case {case}"
            );
            let Outcome::Clauses(eager) = clauses(&mut r, &component, &free()) else {
                panic!("case {case}: eager declined");
            };
            agrees(&c, &eager).unwrap_or_else(|e| panic!("case {case}: {e}"));
        }
        assert_eq!(probe::REPORT.with(Cell::get).scalar, 0);
        probe::reset();
    }

    #[test]
    fn scalar_publication_reuses_the_selected_eager_prefix() {
        let mut c = scalar_case(2, true);
        c.heads.remove(2); // no broad existential or body query
        c.body.clear();
        let (mut r, roles, heads, body) = build(&c);
        let component = scope(&c, &roles, &heads, &body);
        let Outcome::Clauses(eager) = clauses(&mut r, &component, &free()) else {
            panic!("eager component declined");
        };
        probe::reset();
        probe::SCALAR.with(|s| s.set(Some(true)));
        let Some(Outcome::Clauses(direct)) =
            scalar_clauses(&r, &component, None::<fn(usize) -> bool>, &free())
        else {
            panic!("scalar component declined");
        };
        probe::reset();
        assert_eq!(direct, eager);
        for rows in [&eager, &direct] {
            assert_eq!(rows.len(), 1);
            assert_eq!(rows[0].s, [0, 1, 2]);
            assert!(rows[0].q.is_empty());
            super::super::dl_root::tests::scalar_prefix_delivers_residual(&rows[0].s);
        }
    }

    #[test]
    fn scalar_point_identity_uses_checker_values() {
        let mut r = Ranges::new();
        let literal = |r: &mut Ranges, l| r.literal_bounded(&l, &|_| true).unwrap();
        let string = literal(&mut r, Literal::simple("same"));
        let typed_string = literal(&mut r, Literal::typed("same", &xsd("string")));
        let one = literal(&mut r, Literal::typed("1", &xsd("integer")));
        let zero_one = literal(&mut r, Literal::typed("01", &xsd("integer")));
        let empty = literal(&mut r, Literal::simple(""));
        assert_eq!(string, typed_string);
        assert_eq!(one, zero_one);
        assert_eq!(r.nf(string).scalar_point_is_string(), Some(true));
        assert_eq!(r.nf(empty).scalar_point_is_string(), Some(true));
        assert_eq!(r.nf(one).scalar_point_is_string(), Some(false));

        let roles = plain(1);
        let a = |range| Atom::AtLeast(0, 1, range);
        let mut heads = vec![a(one), a(zero_one), SCALAR_MAX];
        heads.dedup();
        let component = Component {
            roles: &roles,
            disjoint: &[],
            heads: &heads,
            body: &[],
        };
        probe::reset();
        probe::SCALAR.with(|s| s.set(Some(true)));
        assert_eq!(
            scalar_clauses(&r, &component, None::<fn(usize) -> bool>, &free()),
            Some(Outcome::Clauses(vec![]))
        );
        probe::reset();
    }

    #[test]
    fn scalar_dispatch_polls_before_admission_and_deep_in_row_generation() {
        let c = scalar_case(216, true);
        let (r, roles, heads, body) = build(&c);
        let component = scope(&c, &roles, &heads, &body);
        let no_ground = None::<fn(usize) -> bool>;
        for (poll, work, routed) in [(1, 0, 0), (3, 128, 0), (5, 218, 1), (80, 4_992, 1)] {
            probe::reset();
            let seen = Cell::new(0);
            let stop = || {
                seen.set(seen.get() + 1);
                seen.get() == poll
            };
            let l = Limits {
                stop: &stop,
                ..free()
            };
            assert_eq!(
                scalar_clauses(&r, &component, no_ground, &l),
                Some(Outcome::Stopped)
            );
            let report = probe::REPORT.with(Cell::get);
            assert_eq!((report.scalar_work, report.scalar), (work, routed));
            assert!(seen.get() == poll || seen.get() == poll + 1);
        }
        let own = 3 * heads.len() + 216 + 216 * 215 / 2;
        for cap in [own - 1, own] {
            let l = Limits { cap, ..free() };
            let out = scalar_clauses(&r, &component, no_ground, &l);
            if cap == own {
                assert!(matches!(out, Some(Outcome::Clauses(_))), "{out:?}");
            } else {
                assert_eq!(out, Some(Outcome::Declined(Declined::Cap)));
            }
            assert_eq!(probe::REPORT.with(Cell::get).scalar_work, cap);
        }
        assert!(ground_work(usize::MAX, usize::MAX, usize::MAX, true, 1).is_none());
        assert!(connected_work(usize::MAX, true, true, true).is_none());
        probe::reset();
    }

    #[test]
    fn scalar_admits_scratch_and_output_growth_before_allocating() {
        use super::super::numeric::tests::{admit_add, admit_begin, admit_end, measure, sample};

        let c = scalar_case(18, true);
        let (r, roles, heads, body) = build(&c);
        let component = scope(&c, &roles, &heads, &body);
        let no_ground = None::<fn(usize) -> bool>;
        probe::reset();
        probe::SCALAR.with(|s| s.set(Some(true)));
        // Requests are scratch, the first output, and a replacement with four rows live.
        let mut peak = 0;
        for (refuse, below_peak) in [
            (Some(1), None),
            (Some(2), None),
            (Some(6), None),
            (None, None),
            (None, Some(0)),
            (None, Some(1)),
        ] {
            let cap = below_peak.map_or(usize::MAX, |delta| peak - delta);
            let requests = Cell::new(0);
            let held = Cell::new(0usize);
            let scratch = Cell::new(0);
            let refused_at = Cell::new(None);
            let old_live = Cell::new(0);
            let reserve = |bytes: isize| {
                assert!(bytes > 0);
                requests.set(requests.get() + 1);
                let next = held.get().checked_add(bytes.unsigned_abs()).unwrap();
                if refuse == Some(requests.get()) || next > cap {
                    let s = sample();
                    refused_at.set(Some(s.alloc_events + s.realloc_events));
                    old_live.set(s.live);
                    return false;
                }
                held.set(next);
                admit_add(bytes);
                true
            };
            let mem = |bytes: isize| {
                if bytes < 0 {
                    assert_eq!(scratch.replace(0), -bytes);
                    held.set(held.get() - bytes.unsigned_abs());
                    admit_add(bytes);
                    true
                } else if reserve(bytes) {
                    scratch.set(bytes);
                    true
                } else {
                    false
                }
            };
            let keep = |bytes| reserve(isize::try_from(bytes).unwrap());
            let l = Limits {
                mem: &mem,
                keep: &keep,
                ..free()
            };
            admit_begin();
            let (out, sample) = measure(|| scalar_clauses(&r, &component, no_ground, &l));
            let (measured_peak, over) = admit_end();
            assert_eq!((over, scratch.get()), (0, 0));
            assert_eq!(
                refused_at.get().is_some(),
                refuse.is_some() || below_peak == Some(1)
            );
            if let Some(events) = refused_at.get() {
                assert_eq!(out, Some(Outcome::Stopped));
                assert_eq!(sample.live, 0);
                if let Some(n) = refuse {
                    assert_eq!(requests.get(), n);
                } else {
                    assert!(measured_peak <= cap && requests.get() > 6);
                }
                assert_eq!(events, sample.alloc_events + sample.realloc_events);
                if refuse == Some(6) {
                    assert!(old_live.get() > 18 * std::mem::size_of::<(u32, Rid)>());
                }
            } else {
                assert!(matches!(out, Some(Outcome::Clauses(_))), "{out:?}");
                assert!(requests.get() > 6);
                assert!(refuse.is_none());
                if below_peak.is_some() {
                    assert_eq!(measured_peak, cap);
                } else {
                    peak = measured_peak;
                }
            }
        }
        probe::reset();
    }

    #[test]
    fn scalar_admission_respects_the_numeric_cap_and_caller_charge() {
        use super::super::dtcheck::atoms::Stop;
        use super::super::{Limits as RunLimits, numeric::Budget};
        use std::cell::RefCell;
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};

        let case = scalar_case(18, true);
        let (r, roles, heads, body) = build(&case);
        let component = scope(&case, &roles, &heads, &body);
        let no_ground = None::<fn(usize) -> bool>;
        let run = |cap: Option<usize>, pool_cap: Option<usize>| {
            probe::reset();
            probe::SCALAR.with(|s| s.set(Some(true)));
            let paid = Arc::new(AtomicUsize::new(0));
            let caller = paid.clone();
            let charge = pool_cap.map(|cap| -> Arc<dyn Fn(usize) -> bool + Send + Sync> {
                Arc::new(move |more| {
                    caller
                        .try_update(Ordering::Relaxed, Ordering::Relaxed, |old| {
                            old.checked_add(more).filter(|&total| total <= cap)
                        })
                        .is_ok()
                })
            });
            let limits = RunLimits {
                max_memory: cap,
                charge,
                ..RunLimits::default()
            };
            let budget = Budget::new(&limits, 1024, None);
            budget.baseline(4096).unwrap();
            let stop = Stop::default();
            let meter = Meter {
                guard: RefCell::new(Some(budget.scratch_guard())),
                stop: &stop,
                latched: Cell::new(None),
                ticks: Cell::new(0),
            };
            // Preparation storage is still live when enumeration starts.
            assert!(meter.grow(128));
            let requests = RefCell::new(Vec::new());
            let grow = |bytes| {
                let (base, scratch) = budget.retained_storage();
                requests.borrow_mut().push((base + scratch + bytes, bytes));
                meter.grow(bytes)
            };
            let mem = |bytes: isize| {
                if bytes < 0 {
                    meter.release(bytes.unsigned_abs());
                    true
                } else {
                    grow(bytes.unsigned_abs())
                }
            };
            let limits = Limits {
                mem: &mem,
                keep: &grow,
                stop: &|| meter.stopped(),
                ..free()
            };
            let rows = match scalar_clauses(&r, &component, no_ground, &limits) {
                Some(Outcome::Clauses(rows)) => Some(rows.len()),
                Some(Outcome::Stopped) => None,
                other => panic!("unexpected scalar outcome: {other:?}"),
            };
            let halted = meter.latched.get();
            drop(meter);
            assert_eq!(budget.retained_storage(), (1024 + 4096, 0));
            (
                rows,
                halted,
                requests.into_inner(),
                paid.load(Ordering::Relaxed),
            )
        };

        let (rows, halted, requests, _) = run(None, None);
        assert_eq!(rows, Some(18 + 18 * 17 / 2));
        assert_eq!(halted, None);
        assert_eq!(requests[0].1, 18 * std::mem::size_of::<(u32, Rid)>());
        // Request six replaces the output buffer after four previously admitted rows.
        assert!(requests[5].1 > requests[4].1);
        for denied in [0, 5] {
            let used = requests[denied].0;
            for (cap, pool_cap) in [(Some(used - 1), None), (None, Some(used - 1))] {
                let (rows, halted, seen, paid) = run(cap, pool_cap);
                assert_eq!(rows, None);
                assert_eq!(halted, Some(Halted::Memory(used)));
                assert_eq!(seen, requests[..=denied]);
                if pool_cap.is_some() {
                    let previous = if denied == 0 {
                        used - requests[0].1
                    } else {
                        requests[denied - 1].0
                    };
                    assert_eq!(paid, previous);
                }
            }
        }
        let exact = requests.last().unwrap().0;
        for (cap, pool_cap) in [(Some(exact), None), (None, Some(exact))] {
            let (result, halted, seen, paid) = run(cap, pool_cap);
            assert_eq!(result, rows);
            assert_eq!(halted, None);
            assert_eq!(seen, requests);
            if pool_cap.is_some() {
                assert_eq!(paid, exact);
            }
        }
        probe::reset();
    }

    /// Random small components against the brute-force oracle.
    #[test]
    fn random_components_match_the_oracle() {
        let mut seed = 0x9e37_79b9_7f4a_7c15u64;
        let mut next = |m: u64| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed % m
        };
        let vals = [V::Bool(true), V::Bool(false), V::Int(1), V::Int(2)];
        let mut kinds = [0usize; 4];
        let mut skipped = 0;
        for _ in 0..200 {
            let nr = 1 + next(2) as usize;
            let mut roles = plain(nr);
            for r in &mut roles {
                r.functional = next(3) == 0;
            }
            if nr == 2 && next(2) == 0 {
                roles[0].supers = vec![1];
            }
            let mut disjoint = Vec::new();
            if next(4) == 0 {
                let a = next(nr as u64) as usize;
                let b = next(nr as u64) as usize;
                disjoint.push((a, b));
            }
            let range = |next: &mut dyn FnMut(u64) -> u64| match next(5) {
                0 => R::Full,
                1 => R::Boolean,
                2 => R::Integer,
                3 => R::Not(Box::new(R::One(vec![vals[next(4) as usize]]))),
                _ => {
                    let mut vs = vec![vals[next(4) as usize]];
                    if next(2) == 0 {
                        vs.push(vals[next(4) as usize]);
                    }
                    vs.sort_by_key(|v| format!("{v:?}"));
                    vs.dedup();
                    R::One(vs)
                }
            };
            let atom = |next: &mut dyn FnMut(u64) -> u64| {
                let role = next(nr as u64) as usize;
                let at_least = next(3) != 0;
                // the counts stay small, and [`demand`] skips the cases that need more
                // fresh values than the oracle has
                let n = match (at_least, nr) {
                    (true, 1) => 1 + next(2),
                    (true, _) => 1,
                    _ => next(2),
                };
                A {
                    at_least,
                    role,
                    n,
                    range: range(next),
                }
            };
            let nh = next(4) as usize;
            let nb = next(4) as usize;
            let heads = (0..nh).map(|_| atom(&mut next)).collect();
            let body = (0..nb).map(|_| atom(&mut next)).collect();
            let ranges = (0..nr)
                .map(|_| {
                    if next(4) == 0 {
                        vec![R::Integer]
                    } else {
                        vec![]
                    }
                })
                .collect();
            let c = Case {
                roles,
                ranges,
                disjoint,
                heads,
                body,
            };
            // the oracle's two fresh values of each kind decide only the cases that need no
            // more of them
            if demand(&c) > 2 {
                skipped += 1;
                continue;
            }
            if let Outcome::Clauses(cl) = run_case(&c, &free()) {
                for k in &cl {
                    match (k.s.len(), k.q.len()) {
                        (_, 0) => kinds[0] += 1,
                        (0, _) => kinds[1] += 1,
                        (_, 1) => kinds[2] += 1,
                        _ => kinds[3] += 1,
                    }
                }
            }
            differential(&c);
        }
        // the cases reach conflicts, clauses without heads, units and covers, and most
        // cases are decided
        assert!(kinds.iter().all(|&n| n > 0), "{kinds:?}");
        assert!(skipped < 100, "{skipped} of 200 cases skipped");
    }

    /// The clauses of a case by the connected enumeration and by the exhaustive one.
    fn both(c: &Case) -> (Outcome, Outcome) {
        let (mut r, roles, heads, body) = build(c);
        let comp = Component {
            roles: &roles,
            disjoint: &c.disjoint,
            heads: &heads,
            body: &body,
        };
        let a = clauses(&mut r, &comp, &free());
        let b = clauses_exhaustive(&mut r, &comp, &free());
        (a, b)
    }

    fn clause_set(cl: &[Clause]) -> BTreeSet<(Vec<u32>, Vec<u32>)> {
        cl.iter().map(|k| (k.s.clone(), k.q.clone())).collect()
    }

    /// A random component with up to four properties under a closed hierarchy, functional
    /// properties and their subproperties, disjoint pairs, a property disjoint from itself,
    /// property ranges, finite cells, heads of both kinds and body atoms equal to heads.
    fn rich_case(next: &mut dyn FnMut(u64) -> u64) -> Case {
        let vals = [
            V::Bool(true),
            V::Bool(false),
            V::Int(1),
            V::Int(2),
            V::Str(0),
        ];
        let nr = 1 + next(4) as usize;
        let mut roles = plain(nr);
        // each property may sit below any later one, and the closure is taken
        let mut above = vec![vec![false; nr]; nr];
        for (i, row) in above.iter_mut().enumerate() {
            for cell in &mut row[i + 1..] {
                *cell = next(3) == 0;
            }
        }
        for k in 0..nr {
            for i in 0..nr {
                for j in 0..nr {
                    if above[i][k] && above[k][j] {
                        above[i][j] = true;
                    }
                }
            }
        }
        for (i, r) in roles.iter_mut().enumerate() {
            r.supers = (0..nr).filter(|&j| above[i][j]).collect();
            r.functional = next(4) == 0;
        }
        let mut disjoint = Vec::new();
        for _ in 0..next(3) {
            let a = next(nr as u64) as usize;
            let b = next(nr as u64) as usize;
            disjoint.push((a.min(b), a.max(b)));
        }
        disjoint.sort_unstable();
        disjoint.dedup();
        let range = |next: &mut dyn FnMut(u64) -> u64| match next(6) {
            0 => R::Full,
            1 => R::Boolean,
            2 => R::Integer,
            3 => R::Not(Box::new(R::One(vec![vals[next(5) as usize]]))),
            4 => R::Not(Box::new(R::Boolean)),
            _ => {
                let mut vs = vec![vals[next(5) as usize]];
                if next(2) == 0 {
                    vs.push(vals[next(5) as usize]);
                }
                vs.sort_by_key(|v| format!("{v:?}"));
                vs.dedup();
                R::One(vs)
            }
        };
        let atom = |next: &mut dyn FnMut(u64) -> u64| {
            let role = next(nr as u64) as usize;
            let at_least = next(3) != 0;
            let n = if at_least { 1 + next(3) } else { next(3) };
            A {
                at_least,
                role,
                n,
                range: range(next),
            }
        };
        let nh = next(7) as usize;
        let heads: Vec<A> = (0..nh).map(|_| atom(next)).collect();
        let mut body: Vec<A> = Vec::new();
        for _ in 0..next(6) {
            // a body atom is often one of the heads, as in a run, or a single value, as
            // the covers of a finite range need
            match next(3) {
                0 if !heads.is_empty() => {
                    body.push(heads[next(heads.len() as u64) as usize].clone());
                }
                1 => body.push(some(
                    next(nr as u64) as usize,
                    R::One(vec![vals[next(5) as usize]]),
                )),
                _ => body.push(atom(next)),
            }
        }
        let ranges = (0..nr)
            .map(|_| match next(5) {
                0 => vec![R::Integer],
                1 => vec![R::Not(Box::new(R::One(vec![V::Int(1)])))],
                _ => vec![],
            })
            .collect();
        Case {
            roles,
            ranges,
            disjoint,
            heads,
            body,
        }
    }

    /// A component of one or two properties, the first below the second, whose heads are
    /// finite or integer ranges and whose body atoms are mostly single values, so that its
    /// covers have several disjuncts.
    fn cover_case(next: &mut dyn FnMut(u64) -> u64) -> Case {
        let vals = [V::Bool(true), V::Bool(false), V::Int(1), V::Int(2)];
        let nr = 1 + next(2) as usize;
        let mut roles = plain(nr);
        if nr == 2 {
            roles[0].supers = vec![1];
        }
        roles[nr - 1].functional = next(3) == 0;
        let head = |next: &mut dyn FnMut(u64) -> u64| {
            let role = next(nr as u64) as usize;
            match next(5) {
                0 => some(role, R::Boolean),
                1 => min(role, 2, R::Boolean),
                2 => some(role, R::One(vec![V::Int(1), V::Int(2)])),
                3 => min(role, 2, R::Full),
                _ => max(role, 1, R::Full),
            }
        };
        let heads: Vec<A> = (0..1 + next(4)).map(|_| head(next)).collect();
        let body: Vec<A> = (0..2 + next(4))
            .map(|_| {
                let role = next(nr as u64) as usize;
                if next(4) == 0 {
                    min(role, 2, R::Integer)
                } else {
                    some(role, R::One(vec![vals[next(4) as usize]]))
                }
            })
            .collect();
        Case {
            roles,
            ranges: vec![vec![]; nr],
            disjoint: vec![],
            heads,
            body,
        }
    }

    /// The connected enumeration finds every minimal pair that the enumeration of every
    /// set finds, and no other, on random components with shared functional properties,
    /// disjoint pairs, ranges, finite cells, at-most heads and body atoms equal to heads.
    #[test]
    fn the_connected_enumeration_matches_the_exhaustive_one() {
        let mut seed = 0x2545_f491_4f6c_dd1du64;
        let mut next = |m: u64| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed % m.max(1)
        };
        let (mut compared, mut clauses_seen, mut wide) = (0, 0, 0);
        for i in 0..4000 {
            // a quarter of the cases are one or two properties over finite ranges and
            // single values, whose covers are wide
            let c = if i % 4 == 0 {
                cover_case(&mut next)
            } else {
                rich_case(&mut next)
            };
            match both(&c) {
                (Outcome::Clauses(a), Outcome::Clauses(b)) => {
                    assert_eq!(clause_set(&a), clause_set(&b), "case {i}");
                    assert_eq!(a.len(), b.len(), "case {i}: no clause twice");
                    compared += 1;
                    clauses_seen += a.len();
                    wide += a.iter().filter(|k| k.s.len() + k.q.len() >= 3).count();
                }
                (Outcome::Declined(x), Outcome::Declined(y)) => assert_eq!(x, y, "case {i}"),
                (a, b) => panic!("case {i}: {a:?} against {b:?}"),
            }
        }
        assert!(
            compared > 3500 && clauses_seen > 4000 && wide > 200,
            "{compared} {clauses_seen} {wide}"
        );
    }

    #[test]
    fn local_signatures_return_exactly_the_enabled_exhaustive_conflicts_and_covers() {
        let mut seed = 179u64;
        let mut next = |m: u64| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed % m.max(1)
        };
        let mut checked = 0;
        for i in 0..48 {
            let c = if i % 2 == 0 {
                cover_case(&mut next)
            } else {
                rich_case(&mut next)
            };
            let (mut r, roles, heads, body) = build(&c);
            let full = scope(&c, &roles, &heads, &body);
            let Outcome::Clauses(all) = clauses_exhaustive(&mut r, &full, &free()) else {
                continue;
            };
            for mask in 1usize..1 << heads.len() {
                let held: Vec<_> = (0..heads.len()).filter(|i| mask & (1 << i) != 0).collect();
                let local: Vec<_> = held.iter().map(|&i| heads[i]).collect();
                let expected: BTreeSet<_> = all
                    .iter()
                    .filter(|row| row.s.iter().all(|i| mask & (1 << i) != 0))
                    .map(|row| (row.s.clone(), row.q.clone()))
                    .collect();
                let sub = scope(&c, &roles, &local, &body);
                let Outcome::Clauses(mut got) = lazy::local_clauses(&r, &sub, &free()) else {
                    panic!("local check declined for case {i}, mask {mask}");
                };
                for row in &mut got {
                    for i in &mut row.s {
                        *i = held[*i as usize] as u32;
                    }
                }
                assert_eq!(clause_set(&got), expected, "case {i}, mask {mask}");
                checked += 1;
            }
        }
        assert!(checked > 100);
    }

    /// A component with many properties and few atoms holds tables linear in its
    /// properties and a graph over the properties of its atoms and those above them,
    /// whatever its disjoint pairs. The tables take about 1.5 MiB for one atom here, where a table over
    /// every pair of properties would hold 128 MiB (roadmap item 1388).
    #[test]
    fn a_component_with_many_properties_and_few_atoms_holds_little() {
        let nr = 32_768;
        let mut roles = plain(nr);
        for r in roles.iter_mut().skip(1) {
            r.supers = vec![0];
        }
        let base = Case {
            roles,
            ranges: vec![],
            disjoint: vec![(1, 2), (3, 4)],
            heads: vec![value(0, V::Int(1))],
            body: vec![],
        };
        let most_held = |c: &Case| {
            let held = Cell::new(0isize);
            let most = Cell::new(0isize);
            let mem = |d: isize| {
                held.set(held.get() + d);
                most.set(most.get().max(held.get()));
                true
            };
            let l = Limits {
                mem: &mem,
                ..free()
            };
            let out = run_case(c, &l);
            assert_eq!(held.get(), 0);
            (out, usize::try_from(most.get()).unwrap())
        };
        let (out, most) = most_held(&base);
        assert_eq!(out, Outcome::Clauses(Vec::new()));
        assert!(most < 4 << 20, "{most}");
        // one value on each of two disjoint leaves is a conflict, which the sparse
        // partners find
        let c = Case {
            heads: vec![value(1, V::Int(1)), value(2, V::Int(1))],
            ..base
        };
        let (out, most) = most_held(&c);
        let Outcome::Clauses(cl) = out else {
            panic!("the enumeration declined");
        };
        assert_eq!(cl.len(), 1);
        assert_eq!((cl[0].s.clone(), cl[0].q.clone()), (vec![0, 1], vec![]));
        assert!(most < 4 << 20, "{most}");
    }

    /// The entries of the subsumption scan and the words of the rows of properties count
    /// toward one interval of [`POLL`], so a long scan of the emitted pairs and wide rows
    /// of properties read the stop at most [`POLL`] units apart (roadmap item 1388).
    #[test]
    fn the_stop_is_read_every_poll_units_of_work() {
        fn gap(c: &Case, cap: usize) -> u64 {
            let last = Cell::new(0u64);
            let most = Cell::new(0u64);
            let stop = || {
                let v = VISITS.with(|v| v.get());
                most.set(most.get().max(v - last.get()));
                last.set(v);
                false
            };
            VISITS.with(|v| v.set(0));
            let l = Limits {
                stop: &stop,
                cap,
                ..free()
            };
            let out = run_case(c, &l);
            assert!(matches!(out, Outcome::Clauses(_)), "{out:?}");
            let end = VISITS.with(|v| v.get());
            assert!(end > 4 * POLL as u64, "{end}");
            most.get().max(end - last.get())
        }
        // forty values of a functional property: each pair is a conflict, and each
        // candidate pair scans the conflicts emitted before it
        let mut roles = plain(1);
        roles[0].functional = true;
        let c = Case {
            roles,
            ranges: vec![vec![]],
            disjoint: vec![],
            heads: (0..40).map(|i| value(0, V::Int(100 + i))).collect(),
            body: vec![],
        };
        assert!(gap(&c, CAP) <= POLL as u64);
        // a thousand values on as many properties, whose rows of sixteen words every
        // pair of values reads
        let c = Case {
            roles: plain(1000),
            ranges: vec![],
            disjoint: vec![],
            heads: (0..1000).map(|i| value(i, V::Int(1))).collect(),
            body: vec![],
        };
        assert!(gap(&c, CAP) <= POLL as u64);
    }

    /// The scan of the links between elements reads the stop and is admitted before it
    /// starts. With body atoms alone no element is of the at-least kind, so no check runs,
    /// and a stop or a memory refusal can only end the scan (roadmap item 1388).
    #[test]
    fn the_scan_of_the_links_polls_and_is_admitted() {
        let body: Vec<A> = (0..200).map(|i| value(0, V::Int(i))).collect();
        let c = Case {
            roles: plain(1),
            ranges: vec![vec![]],
            disjoint: vec![],
            heads: vec![],
            body,
        };
        assert_eq!(run_case(&c, &free()), Outcome::Clauses(Vec::new()));
        // the 19,900 pairs read the stop every POLL steps
        let polls = Cell::new(0usize);
        let count = || {
            polls.set(polls.get() + 1);
            false
        };
        let l = Limits {
            stop: &count,
            ..free()
        };
        assert_eq!(run_case(&c, &l), Outcome::Clauses(Vec::new()));
        assert!(polls.get() >= 200 * 199 / 2 / POLL, "{}", polls.get());
        // a stop past the 801 steps of the local properties and the element tables ends
        // the pair scan
        let calls = Cell::new(0usize);
        let stop = || {
            calls.set(calls.get() + 1);
            calls.get() > 15
        };
        let l = Limits {
            stop: &stop,
            ..free()
        };
        assert_eq!(run_case(&c, &l), Outcome::Stopped);
        assert_eq!(calls.get(), 16);
        // a meter that admits the negations and nothing more refuses the tables
        let held = Cell::new(0isize);
        let neg = isize::try_from(200 * std::mem::size_of::<Atom>()).unwrap();
        let mem = |d: isize| {
            if d > 0 && held.get() + d > neg {
                return false;
            }
            held.set(held.get() + d);
            true
        };
        let l = Limits {
            mem: &mem,
            ..free()
        };
        assert_eq!(run_case(&c, &l), Outcome::Stopped);
        assert_eq!(held.get(), 0);
    }

    /// The partner offsets sum past `u32::MAX` without wrapping, as a dense disjointness of
    /// 65,537 properties gives 4,295,032,832 partner entries (roadmap item 1388).
    #[test]
    #[cfg(target_pointer_width = "64")]
    fn the_partner_offsets_pass_the_32_bit_range() {
        let big = u32::MAX as usize;
        let mut off = vec![0, big, 1, big, 2];
        partner_offsets(&mut off, &mut || Ok::<(), ()>(())).unwrap();
        assert_eq!(off, vec![0, big, big + 1, 2 * big + 1, 2 * big + 3]);
        // 65,537 properties, each the partner of the other 65,536
        let n = 65_537usize;
        let mut off = vec![n - 1; n + 1];
        off[0] = 0;
        partner_offsets(&mut off, &mut || Ok::<(), ()>(())).unwrap();
        assert_eq!(off[n], 4_295_032_832);
        assert!(off[n] > big);
        assert!(off.windows(2).all(|w| w[0] <= w[1]));
        // the tables are sized with offsets of a word each
        let word = std::mem::size_of::<usize>();
        assert_eq!(table_bytes(10, 3), Some(10 * 8 + 11 * word * 2 + 3 * 2 * 4));
    }

    /// Atoms that share no link give no clause between them, and the enumeration visits
    /// only the single atoms. Forty values of a property that is not functional take one
    /// check each, where the sets of heads would pass any cap.
    #[test]
    fn unlinked_atoms_take_one_check_each() {
        let mut heads = Vec::new();
        for i in 0..40 {
            heads.push(some(0, R::One(vec![V::Int(100 + i)])));
        }
        let c = Case {
            roles: plain(1),
            ranges: vec![vec![]],
            disjoint: vec![],
            heads: heads.clone(),
            body: heads,
        };
        let l = Limits { cap: 200, ..free() };
        assert_eq!(run_case(&c, &l), Outcome::Clauses(Vec::new()));
        // under a functional property the values conflict in pairs, which the
        // enumeration finds without visiting a larger set
        let mut c = c;
        c.roles[0].functional = true;
        let l = Limits {
            cap: 40 + 2 * 40 * 40,
            ..free()
        };
        let Outcome::Clauses(cl) = run_case(&c, &l) else {
            panic!("the enumeration declined");
        };
        assert_eq!(cl.len(), 40 * 39 / 2);
        assert!(cl.iter().all(|k| k.s.len() == 2 && k.q.is_empty()));
    }
}
