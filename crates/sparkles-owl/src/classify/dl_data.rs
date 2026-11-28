//! The valid clauses of a datatype checker component for Tier D (F24, "The disjunctive
//! rules", roadmap item 768).
//!
//! Tier D takes the data restrictions of an unrooted run without counting as atoms of
//! the datatype checker and decides them with static clauses instead of a theory rule in
//! its saturation. A clause `⊓S ⊑ ⊔Q` relates a set `S` of the component's head atoms,
//! those a context may hold, to a set `Q` of its body atoms, those that occur negatively
//! and so fire rules. It is valid when no element holds every atom of `S` and none of
//! `Q`, which the checker decides as one problem over the properties of both sets and
//! the properties above them, with their ranges, their functionality and the disjoint
//! pairs among them. A clause with an empty `Q` is a conflict.
//!
//! The enumeration emits each valid pair that no emitted pair subsumes, where `(S', Q')`
//! subsumes `(S, Q)` when `S' ⊆ S` and `Q' ⊆ Q`. It visits the sets `S` by size and, for
//! each, the sets `Q` by size, so every pair below one is visited before it, and two pairs
//! that are minimal in different directions, a smaller `S` with a larger `Q` and a larger
//! `S` with a smaller `Q`, are both kept. The body atoms equal to an atom of `S` are no
//! candidates for `Q`, since such a pair holds whatever the theory says. Before it visits
//! the sets `Q` of one `S`, it asks whether `S` refutes the negation of every candidate
//! together, and skips them when it does not, since no subset is unsatisfiable then. An
//! answer past the checker's bounds on that check visits them anyway.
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
use rustc_hash::{FxHashMap, FxHashSet};
use std::cell::Cell;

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
    /// the most sets visited and checks made together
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

impl Run<'_, '_> {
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

    fn subsumed(&self, s: &Mask, q: &Mask) -> bool {
        self.found
            .iter()
            .any(|(fs, fq)| fs.within(s) && fq.within(q))
    }

    /// Whether the heads `s` with the negations of the body atoms `q` are unsatisfiable.
    fn unsat(&mut self, r: &mut Ranges, s: &[usize], q: &[usize]) -> Result<bool, End> {
        self.step()?;
        let roles = self.c.roles;
        let atoms = s
            .iter()
            .map(|&i| self.c.heads[i])
            .chain(q.iter().map(|&j| self.neg[j]));
        // the properties of the atoms and those above them, numbered for the problem, in
        // tables admitted before they are made
        let tables = isize::try_from(numbering_bytes(roles.len())).unwrap_or(isize::MAX);
        if !(self.l.mem)(tables) {
            return Err(End::Stopped);
        }
        let mut at: Vec<Option<usize>> = vec![None; roles.len()];
        let mut used: Vec<usize> = Vec::with_capacity(roles.len());
        let add = |p: usize, at: &mut Vec<Option<usize>>, used: &mut Vec<usize>| {
            if at[p].is_none() {
                at[p] = Some(used.len());
                used.push(p);
            }
        };
        for a in atoms.clone() {
            let p = role_of(a);
            add(p, &mut at, &mut used);
            for &sp in &roles[p].supers {
                add(sp, &mut at, &mut used);
            }
        }
        let est = problem_bytes(roles, &used, self.c.disjoint.len(), s.len() + q.len());
        let est = isize::try_from(est).unwrap_or(isize::MAX);
        if !(self.l.mem)(est) {
            (self.l.mem)(-tables);
            return Err(End::Stopped);
        }
        let mut p = Problem {
            props: Vec::with_capacity(used.len()),
            disjoint: Vec::new(),
            atoms: Vec::with_capacity(s.len() + q.len() + used.len()),
        };
        for &r in &used {
            p.props.push(Prop {
                supers: roles[r].supers.iter().filter_map(|&sp| at[sp]).collect(),
                ranges: roles[r].ranges.clone(),
            });
            if roles[r].functional {
                p.atoms.push(Atom::AtMost(at[r].unwrap(), 1, Ranges::FULL));
            }
        }
        for &(x, y) in self.c.disjoint {
            if let (Some(i), Some(j)) = (at[x], at[y]) {
                p.disjoint.push((i, j));
            }
        }
        for a in atoms {
            p.atoms.push(with_role(a, at[role_of(a)].unwrap()));
        }
        let answer = solve::check_bounded(
            r,
            &p,
            &self.l.bounds,
            self.l.stop,
            self.l.admit_ranges,
            self.l.mem,
        );
        drop(p);
        drop((at, used));
        (self.l.mem)(-est);
        (self.l.mem)(-tables);
        match answer {
            Answer::Unsat => Ok(true),
            Answer::Sat => Ok(false),
            Answer::Unknown(Why::Bound) => Err(End::Declined(Declined::Bound)),
            Answer::Unknown(Why::Uncounted) => Err(End::Declined(Declined::Uncounted)),
            Answer::Unknown(Why::Stopped) => Err(End::Stopped),
        }
    }

    fn emit(&mut self, s: &[usize], q: &[usize]) -> Result<(), End> {
        let found = Mask::bytes_of(self.c.heads.len())
            .saturating_add(Mask::bytes_of(self.c.body.len()))
            .saturating_add(std::mem::size_of::<(Mask, Mask)>());
        let kept = s
            .len()
            .saturating_add(q.len())
            .saturating_mul(4)
            .saturating_add(std::mem::size_of::<Clause>());
        if !(self.l.mem)(isize::try_from(found).unwrap_or(isize::MAX)) {
            return Err(End::Stopped);
        }
        self.temp = self.temp.saturating_add(found);
        if !(self.l.keep)(kept) {
            return Err(End::Stopped);
        }
        let sm = Mask::of(self.c.heads.len(), s);
        let qm = Mask::of(self.c.body.len(), q);
        self.found.push((sm, qm));
        self.out.push(Clause {
            s: s.iter().map(|&i| i as u32).collect(),
            q: q.iter().map(|&j| j as u32).collect(),
        });
        Ok(())
    }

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
    fn visit(&mut self, r: &mut Ranges, s: &[usize]) -> Result<(), End> {
        let nb = self.c.body.len();
        let sm = Mask::of(self.c.heads.len(), s);
        let empty = Mask::new(nb);
        if self.subsumed(&sm, &empty) {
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
                if !self.subsumed(&sm, &qm) && self.unsat(r, s, &q)? {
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
    // Every set of heads is visited, and every single head is checked as a conflict, so
    // 2^heads visits and heads checks past the cap decline before any check.
    if u32::try_from(c.heads.len())
        .ok()
        .and_then(|n| 1usize.checked_shl(n))
        .and_then(|sets| sets.checked_add(c.heads.len()))
        .is_none_or(|work| work > l.cap)
    {
        return Outcome::Declined(Declined::Cap);
    }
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
        found: Vec::new(),
        out: Vec::new(),
        temp: 0,
    };
    let end = run.all(r);
    (l.mem)(-isize::try_from(run.temp).unwrap_or(isize::MAX));
    drop(run.neg);
    (l.mem)(-neg_bytes);
    match end {
        Ok(()) => Outcome::Clauses(run.out),
        Err(End::Declined(d)) => Outcome::Declined(d),
        Err(End::Stopped) => Outcome::Stopped,
    }
}

/// What [`wire`] did for a run.
#[derive(Debug, PartialEq, Eq)]
pub enum Wired {
    /// the clauses are in the axioms: the components with atoms, the most head and body
    /// atoms of one of them, the clauses and the run's atoms, which no later step of the
    /// run may add to
    Added {
        comps: usize,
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
        let mut g = self.guard.borrow_mut();
        match g.as_mut().map(|g| g.grow(bytes)) {
            None | Some(Ok(())) => true,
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
            g.release(bytes);
        }
    }

    fn stopped(&self) -> bool {
        if self.latched.get().is_some() {
            return true;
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
        let t = self.ticks.get().wrapping_add(1);
        self.ticks.set(t);
        t.is_multiple_of(POLL) && self.stopped()
    }
}

/// The bytes that a hash map or set of `n` entries of `entry` bytes holds at most.
fn table_bytes(n: usize, entry: usize) -> usize {
    n.saturating_mul(entry.saturating_add(1)).saturating_mul(2)
}

/// The atoms in the negative positions that the index registers, by atom id, or `None`
/// once the meter stops. The walk marks a node when it is pushed, so the stack holds
/// each node at most once.
fn body_atoms(it: &Interner, ax: &Axioms, m: &Meter<'_>) -> Option<Vec<bool>> {
    let n = it.nodes.len();
    let marks = n.saturating_add(it.dt.atoms.len());
    if !m.grow(marks) {
        return None;
    }
    let mut seen = vec![false; n];
    let mut out = vec![false; it.dt.atoms.len()];
    let mut roots: Vec<Ex> = Vec::new();
    let mut held = 0usize;
    let mut push = |roots: &mut Vec<Ex>, seen: &mut [bool], e: Ex| -> bool {
        let Some(s) = seen.get_mut(e as usize) else {
            return true;
        };
        if *s {
            return true;
        }
        *s = true;
        if roots.len() == roots.capacity() {
            let more = roots.capacity().max(8);
            let bytes = more.saturating_mul(std::mem::size_of::<Ex>());
            if !m.grow(bytes) {
                return false;
            }
            held = held.saturating_add(bytes);
            roots.reserve_exact(more);
        }
        roots.push(e);
        true
    };
    let mut ok = true;
    {
        let mut add = |e: Ex| {
            ok = ok && !m.tick() && push(&mut roots, &mut seen, e);
        };
        ax.subs.iter().for_each(|&(a, _)| add(a));
        ax.disjoint.iter().flatten().for_each(|&e| add(e));
        ax.keys.iter().for_each(|k| add(k.class));
        if let Some(h) = &ax.horn {
            h.premises.iter().for_each(|&e| add(e));
        }
        if let Some(d) = &ax.dl {
            d.clauses
                .iter()
                .flat_map(|(b, _)| b.iter())
                .for_each(|&e| add(e));
            d.atmost.iter().for_each(|&(_, _, _, b)| add(b));
            for (guard, _, _, b, _) in &d.lazy {
                if let Some(g) = *guard {
                    add(g);
                }
                add(*b);
            }
        }
    }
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
            Node::DtAtom(id) => {
                if let Some(slot) = out.get_mut(id as usize) {
                    *slot = true;
                }
            }
            _ => {}
        }
    }
    drop(roots);
    drop(seen);
    m.release(held.saturating_add(n));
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
}

/// The jobs of the components with atoms, with every table admitted before it is made
/// and the stop read in every loop. The inputs that each role reads, its ranges, its
/// functionality and its disjoint pairs, are grouped by role and component in one pass,
/// so the preparation is linear in the axioms beside the closures of the properties.
fn prepare(it: &Interner, ax: &Axioms, all_body: bool, m: &Meter<'_>) -> Result<Prepared, Wired> {
    let Some(run) = it.dt_run.as_deref() else {
        return Err(Wired::Declined("no checker components".into()));
    };
    let ex = std::mem::size_of::<Option<Ex>>();
    let atoms_n = it.dt.atoms.len();
    let roles_n = it.roles.len();
    if !m.grow(atoms_n.saturating_mul(ex)) {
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
    // the component of each data role on the checker
    let comp_of_role = |r: u32| -> Option<u32> {
        match it.roles.get(r as usize) {
            Some(RoleName::Data(d)) if run.comps.checker(d) => run.comps.component(d),
            _ => None,
        }
    };
    let u32_ = std::mem::size_of::<u32>();
    let groups = std::mem::size_of::<(u32, Vec<u32>)>();
    // the atoms and the roles of each component, in id order
    let grouped = table_bytes(atoms_n.saturating_add(roles_n), groups)
        .saturating_add(atoms_n.saturating_add(roles_n).saturating_mul(u32_));
    if !m.grow(grouped) {
        return Err(Wired::Stopped);
    }
    let mut atoms_of: FxHashMap<u32, Vec<u32>> = FxHashMap::default();
    for (id, k) in it.dt.atoms.iter().enumerate() {
        if m.tick() {
            return Err(Wired::Stopped);
        }
        if node_of[id].is_none() {
            continue;
        }
        let Some(c) = comp_of_role(k.role) else {
            return Err(Wired::Declined(format!(
                "a data atom of role {} outside the checker",
                k.role
            )));
        };
        atoms_of.entry(c).or_default().push(id as u32);
    }
    let mut roles_of: FxHashMap<u32, Vec<IxRole>> = FxHashMap::default();
    for r in 0..roles_n as IxRole {
        if m.tick() {
            return Err(Wired::Stopped);
        }
        if let Some(c) = comp_of_role(r) {
            roles_of.entry(c).or_default().push(r);
        }
    }
    let body = if all_body {
        None
    } else {
        match body_atoms(it, ax, m) {
            Some(b) => Some(b),
            None => return Err(Wired::Stopped),
        }
    };
    // the inputs of each role, grouped once
    let by_role = table_bytes(
        ax.dt_ranges
            .len()
            .saturating_add(ax.functional.len())
            .saturating_add(ax.role_subs.len()),
        std::mem::size_of::<(IxRole, Vec<Rid>)>(),
    )
    .saturating_add(
        ax.dt_ranges
            .len()
            .saturating_add(ax.role_subs.len())
            .saturating_mul(std::mem::size_of::<Rid>().max(u32_)),
    )
    .saturating_add(table_bytes(
        ax.dt_disjoint.len(),
        std::mem::size_of::<(u32, Vec<(IxRole, IxRole)>)>(),
    ))
    .saturating_add(
        ax.dt_disjoint
            .len()
            .saturating_mul(std::mem::size_of::<(IxRole, IxRole)>()),
    );
    if !m.grow(by_role) {
        return Err(Wired::Stopped);
    }
    let mut ranges_of: FxHashMap<IxRole, Vec<Rid>> = FxHashMap::default();
    for &(r, x) in &ax.dt_ranges {
        if m.tick() {
            return Err(Wired::Stopped);
        }
        ranges_of.entry(r).or_default().push(x);
    }
    let mut functional: FxHashSet<IxRole> = FxHashSet::default();
    for &r in &ax.functional {
        if m.tick() {
            return Err(Wired::Stopped);
        }
        functional.insert(r);
    }
    let mut disjoint_of: FxHashMap<u32, Vec<(IxRole, IxRole)>> = FxHashMap::default();
    for &(a, b) in &ax.dt_disjoint {
        if m.tick() {
            return Err(Wired::Stopped);
        }
        if let (Some(c), Some(d)) = (comp_of_role(a), comp_of_role(b))
            && c == d
        {
            disjoint_of.entry(c).or_default().push((a, b));
        }
    }
    let mut sup: FxHashMap<IxRole, Vec<IxRole>> = FxHashMap::default();
    for &(a, b) in &ax.role_subs {
        if m.tick() {
            return Err(Wired::Stopped);
        }
        if a != b && comp_of_role(a).is_some() && comp_of_role(b).is_some() {
            sup.entry(a).or_default().push(b);
        }
    }
    let mut comps: Vec<u32> = atoms_of.keys().copied().collect();
    comps.sort_unstable();
    let usize_ = std::mem::size_of::<usize>();
    let mut jobs = Vec::with_capacity(comps.len());
    let mut atoms = Vec::with_capacity(comps.len());
    if !m.grow(comps.len().saturating_mul(
        std::mem::size_of::<Job>().saturating_add(std::mem::size_of::<(Vec<Atom>, Vec<Atom>)>()),
    )) {
        return Err(Wired::Stopped);
    }
    for c in comps {
        let roles = roles_of.remove(&c).unwrap_or_default();
        let nr = roles.len();
        // the numbering of the component's roles, the closure of one role, at most every
        // role of the run, and the component's properties without their supers
        let numbering = table_bytes(nr, std::mem::size_of::<(IxRole, usize)>());
        let closure = table_bytes(roles_n, u32_).saturating_add(roles_n.saturating_mul(u32_));
        let local_bytes = nr.saturating_mul(std::mem::size_of::<Role>());
        if !m.grow(
            numbering
                .saturating_add(closure)
                .saturating_add(local_bytes),
        ) {
            return Err(Wired::Stopped);
        }
        let at: FxHashMap<IxRole, usize> = roles.iter().enumerate().map(|(i, &r)| (r, i)).collect();
        let mut local = Vec::with_capacity(nr);
        for &r in &roles {
            if m.tick() {
                return Err(Wired::Stopped);
            }
            // the properties above r, closed
            let mut seen: FxHashSet<IxRole> = FxHashSet::default();
            let mut todo = vec![r];
            while let Some(x) = todo.pop() {
                if m.tick() {
                    return Err(Wired::Stopped);
                }
                for &y in sup.get(&x).map_or(&[][..], |v| v.as_slice()) {
                    if y != r && seen.insert(y) {
                        todo.push(y);
                    }
                }
            }
            let ranges = ranges_of.get(&r).map_or(&[][..], |v| v.as_slice());
            let kept = seen
                .len()
                .saturating_mul(usize_)
                .saturating_add(ranges.len().saturating_mul(std::mem::size_of::<Rid>()));
            if !m.grow(kept) {
                return Err(Wired::Stopped);
            }
            let mut supers: Vec<usize> = seen.iter().filter_map(|y| at.get(y).copied()).collect();
            supers.sort_unstable();
            local.push(Role {
                supers,
                ranges: ranges.to_vec(),
                functional: functional.contains(&r),
            });
        }
        m.release(closure);
        let pairs = disjoint_of.remove(&c).unwrap_or_default();
        if !m.grow(
            pairs
                .len()
                .saturating_mul(std::mem::size_of::<(usize, usize)>()),
        ) {
            return Err(Wired::Stopped);
        }
        let mut disjoint: Vec<(usize, usize)> = pairs
            .iter()
            .filter_map(|(a, b)| Some((*at.get(a)?, *at.get(b)?)))
            .collect();
        disjoint.sort_unstable();
        disjoint.dedup();
        let heads = atoms_of.remove(&c).unwrap_or_default();
        let atom_bytes = heads.len().saturating_mul(
            u32_.saturating_add(std::mem::size_of::<Atom>())
                .saturating_mul(2),
        );
        if !m.grow(atom_bytes) {
            return Err(Wired::Stopped);
        }
        let body_c: Vec<u32> = heads
            .iter()
            .copied()
            .filter(|&id| body.as_ref().is_none_or(|b| b[id as usize]))
            .collect();
        let atom = |id: u32| {
            let k = it.dt.atoms[id as usize];
            let i = at[&k.role];
            if k.at_least {
                Atom::AtLeast(i, k.n, k.range)
            } else {
                Atom::AtMost(i, k.n, k.range)
            }
        };
        let h: Vec<Atom> = heads.iter().map(|&id| atom(id)).collect();
        let b: Vec<Atom> = body_c.iter().map(|&id| atom(id)).collect();
        atoms.push((h, b));
        jobs.push(Job {
            roles,
            local,
            disjoint,
            heads,
            body: body_c,
        });
        m.release(numbering);
    }
    // the tables grouped by role and component end here
    m.release(by_role);
    Ok(Prepared {
        node_of,
        jobs,
        atoms,
    })
}

/// Latches the meter's stop, or a cancellation, in the run's `DtRun`.
fn latch(run: &mut Option<Box<super::dtcheck::atoms::DtRun>>, m: &Meter<'_>) -> Wired {
    let h = m.latched.get().unwrap_or(Halted::Cancelled);
    if let Some(run) = run.as_deref_mut() {
        run.stopped.get_or_insert(h);
    }
    Wired::Stopped
}

/// Adds the valid clauses of every checker component of a Tier D run whose data
/// properties are all the checker's to `ax`, after its normalization. `all_body` takes
/// every atom as a body atom, which tests compare with the registered ones. A stop
/// latches in the run's `DtRun`, which the caller reads. The preparation, the
/// enumeration and the clauses that enter the axioms draw on one scratch guard, which
/// hands the bytes the axioms and the interner keep to the build's baseline at the end.
pub fn wire(it: &mut Interner, ax: &mut Axioms, all_body: bool, cap: usize) -> Wired {
    let Some(run) = it.dt_run.as_deref() else {
        return Wired::Declined("no checker components".into());
    };
    let stop_src = run.stop.clone();
    let guard = run.budget.as_ref().map(|b| b.scratch_guard());
    let m = Meter {
        guard: std::cell::RefCell::new(guard),
        stop: &stop_src,
        latched: Cell::new(None),
        ticks: Cell::new(0),
    };
    if m.stopped() {
        return latch(&mut it.dt_run, &m);
    }
    let Prepared {
        node_of,
        jobs,
        atoms: prepared,
    } = match prepare(it, ax, all_body, &m) {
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
    let limits = Limits {
        cap,
        bounds: Bounds::default(),
        stop: &stopper,
        admit_ranges: &grow,
        mem: &mem,
        keep: &grow,
    };
    // the shared ranges, whose first table the guard admits as the conversions do
    if it.dt.ranges().is_none() && !m.grow(4096) {
        return latch(&mut it.dt_run, &m);
    }
    let ranges = it.dt.ranges_mut();
    if !m.grow(
        prepared
            .len()
            .saturating_mul(std::mem::size_of::<Vec<Clause>>()),
    ) {
        return latch(&mut it.dt_run, &m);
    }
    let mut found: Vec<Vec<Clause>> = Vec::with_capacity(prepared.len());
    let (mut max_heads, mut max_body) = (0, 0);
    for (j, (heads, body)) in jobs.iter().zip(&prepared) {
        max_heads = max_heads.max(heads.len());
        max_body = max_body.max(body.len());
        let c = Component {
            roles: &j.local,
            disjoint: &j.disjoint,
            heads,
            body,
        };
        match clauses(ranges, &c, &limits) {
            Outcome::Clauses(cs) => found.push(cs),
            Outcome::Declined(d) => {
                return Wired::Declined(format!(
                    "{d:?} in a component of {} properties, {} heads and {} body atoms",
                    j.roles.len(),
                    heads.len(),
                    body.len()
                ));
            }
            Outcome::Stopped => return latch(&mut it.dt_run, &m),
        }
    }
    drop(prepared);
    // The clauses enter the axioms while the enumeration's output is live, so their
    // rows and the conjunctions of their heads are admitted first, with the growth of the
    // interner's node table they may cause, and the bytes they keep then pass to the
    // baseline in one step.
    let ex = std::mem::size_of::<Ex>();
    let node = std::mem::size_of::<Node>();
    let (mut rows, mut conjs) = (0usize, 0usize);
    for cl in found.iter().flatten() {
        rows = rows.saturating_add(cl.s.len().saturating_add(cl.q.len()).saturating_mul(ex));
        conjs = conjs.saturating_add(cl.s.len().saturating_sub(1));
    }
    let nodes_growth = if it.nodes.len().saturating_add(conjs) > it.nodes.capacity() {
        it.nodes.capacity().max(conjs).saturating_mul(node)
    } else {
        0
    };
    let publish = rows
        .saturating_add(conjs.saturating_mul(node.saturating_mul(3).saturating_add(16)))
        .saturating_add(nodes_growth)
        .saturating_add(
            found
                .iter()
                .map(Vec::len)
                .sum::<usize>()
                .saturating_mul(std::mem::size_of::<(Vec<Ex>, Vec<Ex>)>()),
        );
    if !m.grow(publish) {
        return latch(&mut it.dt_run, &m);
    }
    let before = it.bytes().saturating_add(ax.bytes());
    let mut n_clauses = 0;
    for (j, cs) in jobs.iter().zip(found) {
        for cl in cs {
            if m.tick() {
                return latch(&mut it.dt_run, &m);
            }
            n_clauses += 1;
            let s: Vec<Ex> =
                cl.s.iter()
                    .map(|&i| node_of[j.heads[i as usize] as usize].expect("an atom's node"))
                    .collect();
            let q: Vec<Ex> =
                cl.q.iter()
                    .map(|&i| node_of[j.body[i as usize] as usize].expect("an atom's node"))
                    .collect();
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
    let kept = it.bytes().saturating_add(ax.bytes()).saturating_sub(before);
    if let Some(g) = m.guard.into_inner()
        && let Err(e) = g.commit_retained(kept)
    {
        let h = match e {
            super::Error::Memory { used, .. } => Halted::Memory(used.max(1)),
            _ => Halted::Cancelled,
        };
        if let Some(run) = it.dt_run.as_deref_mut() {
            run.stopped.get_or_insert(h);
        }
        return Wired::Stopped;
    }
    Wired::Added {
        comps: jobs.len(),
        heads: max_heads,
        body: max_body,
        clauses: n_clauses,
        atoms: n_atoms,
    }
}

/// The bytes of one check's problem beside the checker's own accounting and the tables
/// that number its properties, which [`numbering_bytes`] counts.
fn problem_bytes(roles: &[Role], used: &[usize], disjoint: usize, atoms: usize) -> usize {
    let props = used.iter().fold(0usize, |acc, &r| {
        acc.saturating_add(std::mem::size_of::<Prop>())
            .saturating_add(
                roles[r]
                    .supers
                    .len()
                    .saturating_mul(std::mem::size_of::<usize>()),
            )
            .saturating_add(
                roles[r]
                    .ranges
                    .len()
                    .saturating_mul(std::mem::size_of::<Rid>()),
            )
    });
    props
        .saturating_add(disjoint.saturating_mul(std::mem::size_of::<(usize, usize)>()))
        .saturating_add(
            atoms
                .saturating_add(used.len())
                .saturating_mul(std::mem::size_of::<Atom>()),
        )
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
    #[derive(Clone, Copy, PartialEq, Eq, Debug)]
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
        One(Vec<V>),
        Not(Box<R>),
    }

    impl R {
        fn holds(&self, v: V) -> bool {
            match self {
                R::Full => true,
                R::Boolean => matches!(v, V::Bool(_)),
                R::Integer => matches!(v, V::Int(_)),
                R::One(vs) => vs.contains(&v),
                R::Not(r) => !r.holds(v),
            }
        }
        fn data(&self) -> DataRange {
            match self {
                R::Full => DataRange::Datatype(Datatype::new(vocab::RDFS_LITERAL)),
                R::Boolean => DataRange::Datatype(Datatype::new(xsd("boolean"))),
                R::Integer => DataRange::Datatype(Datatype::new(xsd("integer"))),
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

    /// The universe of the oracle: the named values and `k` fresh integers and strings
    /// that no enumeration holds. Every range of the tests holds all fresh values of one
    /// kind or none, so `k` values of each kind stand for the infinite rest as long as no
    /// element needs more than `k` of one kind, which the cases keep to.
    fn universe(k: u8) -> Vec<V> {
        let mut u = vec![V::Bool(true), V::Bool(false), V::Int(1), V::Int(2)];
        for i in 0..k {
            u.push(V::Int(100 + i64::from(i)));
            u.push(V::Str(i));
        }
        u
    }

    /// Every truth vector over heads and then body atoms that some element realizes,
    /// by brute force over the value sets of each role in the universe.
    fn realized(c: &Case, k: u8) -> BTreeSet<u64> {
        let u = universe(k);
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
        let k = if c.roles.len() >= 3 { 1 } else { 2 };
        let real = realized(c, k);
        let (_, _, heads, body) = build(c);
        let (nh, nb) = (c.heads.len(), c.body.len());
        for h in 0u64..(1 << nh) {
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
        let mut l = free();
        l.cap = 100;
        assert_eq!(run_case(&c, &l), Outcome::Declined(Declined::Cap));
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

    /// `n` heads need `2^n` visits and `n` checks, so sixteen heads pass the default cap
    /// and decline before any visit or check, and a cap one below that work declines four
    /// heads at once while the cap of that work starts the enumeration.
    #[test]
    fn a_component_whose_least_work_passes_the_cap_declines_at_once() {
        for (n, cap, at_once) in [(16, CAP, true), (4, 19, true), (4, 20, false)] {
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
}
