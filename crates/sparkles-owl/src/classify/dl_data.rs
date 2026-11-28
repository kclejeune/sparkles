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
    fn bytes(&self) -> usize {
        self.0.len() * 8
    }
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
        // the properties of the atoms and those above them, numbered for the problem
        let mut at: Vec<Option<usize>> = vec![None; roles.len()];
        let mut used: Vec<usize> = Vec::new();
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
        (self.l.mem)(-est);
        match answer {
            Answer::Unsat => Ok(true),
            Answer::Sat => Ok(false),
            Answer::Unknown(Why::Bound) => Err(End::Declined(Declined::Bound)),
            Answer::Unknown(Why::Uncounted) => Err(End::Declined(Declined::Uncounted)),
            Answer::Unknown(Why::Stopped) => Err(End::Stopped),
        }
    }

    fn emit(&mut self, s: &[usize], q: &[usize]) -> Result<(), End> {
        let sm = Mask::of(self.c.heads.len(), s);
        let qm = Mask::of(self.c.body.len(), q);
        let found = sm
            .bytes()
            .saturating_add(qm.bytes())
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
        self.found.push((sm, qm));
        self.out.push(Clause {
            s: s.iter().map(|&i| i as u32).collect(),
            q: q.iter().map(|&j| j as u32).collect(),
        });
        Ok(())
    }

    fn all(&mut self, r: &mut Ranges) -> Result<(), End> {
        let nh = self.c.heads.len();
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
        let cand: Vec<usize> = (0..nb)
            .filter(|&j| !s.iter().any(|&i| self.c.heads[i] == self.c.body[j]))
            .collect();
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
        for k in 1..=cand.len() {
            let mut pick: Vec<usize> = (0..k).collect();
            loop {
                self.step()?;
                let q: Vec<usize> = pick.iter().map(|&x| cand[x]).collect();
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
    let Some(neg) = c
        .body
        .iter()
        .map(|a| a.negate())
        .collect::<Option<Vec<_>>>()
    else {
        return Outcome::Declined(Declined::Negation);
    };
    // every set of heads is visited, so 2^heads visits past the cap decline before any check
    if u32::try_from(c.heads.len())
        .ok()
        .and_then(|n| 1usize.checked_shl(n))
        .is_none_or(|sets| sets > l.cap)
    {
        return Outcome::Declined(Declined::Cap);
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

/// The atoms in the negative positions that the index registers, by atom id.
fn body_atoms(it: &Interner, ax: &Axioms) -> FxHashSet<u32> {
    let mut roots: Vec<Ex> = ax.subs.iter().map(|&(a, _)| a).collect();
    roots.extend(ax.disjoint.iter().flatten().copied());
    roots.extend(ax.keys.iter().map(|k| k.class));
    if let Some(h) = &ax.horn {
        roots.extend(h.premises.iter().copied());
    }
    if let Some(d) = &ax.dl {
        roots.extend(d.clauses.iter().flat_map(|(b, _)| b.iter().copied()));
        roots.extend(d.atmost.iter().map(|&(_, _, _, b)| b));
        for (guard, _, _, b, _) in &d.lazy {
            roots.extend(*guard);
            roots.push(*b);
        }
    }
    let mut seen: FxHashSet<Ex> = FxHashSet::default();
    let mut out = FxHashSet::default();
    while let Some(e) = roots.pop() {
        if !seen.insert(e) {
            continue;
        }
        match it.nodes[e as usize] {
            Node::Conj(a, b) => {
                roots.push(a);
                roots.push(b);
            }
            Node::Exist(_, f) => roots.push(f),
            Node::DtAtom(id) => {
                out.insert(id);
            }
            _ => {}
        }
    }
    out
}

/// Adds the valid clauses of every checker component of a Tier D run whose data
/// properties are all the checker's to `ax`, after its normalization. `all_body` takes
/// every atom as a body atom, which tests compare with the registered ones. A stop
/// latches in the run's `DtRun`, which the caller reads.
pub fn wire(it: &mut Interner, ax: &mut Axioms, all_body: bool, cap: usize) -> Wired {
    let Some(run) = it.dt_run.as_deref() else {
        return Wired::Declined("no checker components".into());
    };
    let stop = run.stop.clone();
    let budget = run.budget.clone();
    // the expression of each atom
    let mut node_of: Vec<Option<Ex>> = vec![None; it.dt.atoms.len()];
    for (e, n) in it.nodes.iter().enumerate() {
        if let Node::DtAtom(id) = n
            && let Some(slot) = node_of.get_mut(*id as usize)
        {
            *slot = Some(e as Ex);
        }
    }
    let comp_of_role = |r: u32| -> Option<u32> {
        match it.roles.get(r as usize) {
            Some(RoleName::Data(d)) if run.comps.checker(d) => run.comps.component(d),
            _ => None,
        }
    };
    // the atoms of each component, in id order
    let mut atoms_of: FxHashMap<u32, Vec<u32>> = FxHashMap::default();
    for (id, k) in it.dt.atoms.iter().enumerate() {
        if node_of[id].is_none() {
            continue;
        }
        let Some(c) = comp_of_role(k.role) else {
            return Wired::Declined(format!(
                "a data atom of role {} outside the checker",
                k.role
            ));
        };
        atoms_of.entry(c).or_default().push(id as u32);
    }
    let body = if all_body {
        None
    } else {
        Some(body_atoms(it, ax))
    };
    // the data roles of each component, with their numbers there
    let mut roles_of: FxHashMap<u32, Vec<IxRole>> = FxHashMap::default();
    for r in 0..it.roles.len() as IxRole {
        if let Some(c) = comp_of_role(r) {
            roles_of.entry(c).or_default().push(r);
        }
    }
    let mut sup: FxHashMap<IxRole, Vec<IxRole>> = FxHashMap::default();
    for &(a, b) in &ax.role_subs {
        if a != b && comp_of_role(a).is_some() && comp_of_role(b).is_some() {
            sup.entry(a).or_default().push(b);
        }
    }
    struct Job {
        roles: Vec<IxRole>,
        local: Vec<Role>,
        disjoint: Vec<(usize, usize)>,
        heads: Vec<u32>,
        body: Vec<u32>,
    }
    let mut comps: Vec<u32> = atoms_of.keys().copied().collect();
    comps.sort_unstable();
    let mut jobs = Vec::with_capacity(comps.len());
    for c in comps {
        let roles = roles_of.remove(&c).unwrap_or_default();
        let at: FxHashMap<IxRole, usize> = roles.iter().enumerate().map(|(i, &r)| (r, i)).collect();
        let mut local = Vec::with_capacity(roles.len());
        for &r in &roles {
            // the properties above r, closed
            let mut seen: FxHashSet<IxRole> = FxHashSet::default();
            let mut todo = vec![r];
            while let Some(x) = todo.pop() {
                for &y in sup.get(&x).map_or(&[][..], |v| v.as_slice()) {
                    if y != r && seen.insert(y) {
                        todo.push(y);
                    }
                }
            }
            let mut supers: Vec<usize> = seen.iter().filter_map(|y| at.get(y).copied()).collect();
            supers.sort_unstable();
            local.push(Role {
                supers,
                ranges: ax
                    .dt_ranges
                    .iter()
                    .filter(|&&(x, _)| x == r)
                    .map(|&(_, x)| x)
                    .collect(),
                functional: ax.functional.contains(&r),
            });
        }
        let mut disjoint: Vec<(usize, usize)> = ax
            .dt_disjoint
            .iter()
            .filter_map(|(a, b)| Some((*at.get(a)?, *at.get(b)?)))
            .collect();
        disjoint.sort_unstable();
        disjoint.dedup();
        let heads = atoms_of.remove(&c).unwrap_or_default();
        let body_c: Vec<u32> = heads
            .iter()
            .copied()
            .filter(|id| body.as_ref().is_none_or(|b| b.contains(id)))
            .collect();
        jobs.push(Job {
            roles,
            local,
            disjoint,
            heads,
            body: body_c,
        });
    }
    let atom = |id: u32, at: &FxHashMap<IxRole, usize>| {
        let k = it.dt.atoms[id as usize];
        let i = at[&k.role];
        if k.at_least {
            Atom::AtLeast(i, k.n, k.range)
        } else {
            Atom::AtMost(i, k.n, k.range)
        }
    };
    let mut prepared = Vec::with_capacity(jobs.len());
    for j in &jobs {
        let at: FxHashMap<IxRole, usize> =
            j.roles.iter().enumerate().map(|(i, &r)| (r, i)).collect();
        let heads: Vec<Atom> = j.heads.iter().map(|&id| atom(id, &at)).collect();
        let body: Vec<Atom> = j.body.iter().map(|&id| atom(id, &at)).collect();
        prepared.push((heads, body));
    }
    let n_atoms = it.dt.atoms.len();
    let latched: Cell<Option<Halted>> = Cell::new(None);
    let guard = std::cell::RefCell::new(budget.as_ref().map(|b| b.scratch_guard()));
    let grow = |bytes: usize| -> bool {
        let mut g = guard.borrow_mut();
        match g.as_mut().map(|g| g.grow(bytes)) {
            None | Some(Ok(())) => true,
            Some(Err(super::Error::Memory { used, .. })) => {
                latched.set(Some(Halted::Memory(used.max(1))));
                false
            }
            Some(Err(_)) => {
                latched.set(Some(Halted::Cancelled));
                false
            }
        }
    };
    let mem = |bytes: isize| -> bool {
        if bytes >= 0 {
            grow(bytes.unsigned_abs())
        } else {
            if let Some(g) = guard.borrow_mut().as_mut() {
                g.release(bytes.unsigned_abs());
            }
            true
        }
    };
    let stopper = || {
        if latched.get().is_some() {
            return true;
        }
        let h = stop.check();
        if h.is_some() {
            latched.set(h);
        }
        h.is_some()
    };
    let limits = Limits {
        cap,
        bounds: Bounds::default(),
        stop: &stopper,
        admit_ranges: &grow,
        mem: &mem,
        keep: &grow,
    };
    let ranges = it.dt.ranges_mut();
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
            Outcome::Stopped => {
                let h = latched.get().unwrap_or(Halted::Cancelled);
                if let Some(run) = it.dt_run.as_deref_mut() {
                    run.stopped.get_or_insert(h);
                }
                return Wired::Stopped;
            }
        }
    }
    // the clauses in the axioms, whose bytes the run's baseline counts from here on
    let mut n_clauses = 0;
    for (j, cs) in jobs.iter().zip(found) {
        for cl in cs {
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
    drop(guard);
    Wired::Added {
        comps: jobs.len(),
        heads: max_heads,
        body: max_body,
        clauses: n_clauses,
        atoms: n_atoms,
    }
}

/// The bytes of one check's problem beside the checker's own accounting.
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
        .saturating_add(
            roles
                .len()
                .saturating_mul(std::mem::size_of::<Option<usize>>()),
        )
        .saturating_add(std::mem::size_of_val(used))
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
                // two roles that may be disjoint need at most two fresh values of a kind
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
        // the cases reach conflicts, clauses without heads, units and covers
        assert!(kinds.iter().all(|&n| n > 0), "{kinds:?}");
    }
}
