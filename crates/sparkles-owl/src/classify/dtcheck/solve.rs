//! The local problem: whether data restrictions can hold of one element together.
//!
//! The checker counts values by type. A type is a cell, a nonempty intersection of each
//! range involved or its complement, with an upward-closed set of the data properties
//! involved, the properties that relate the element to the values of that type. Each
//! type has an unknown count of distinct values. A minimum or maximum bounds the sum of
//! the types whose cell is within its range and whose set holds its property, a range
//! of a property and a disjointness forbid types, and the types of one cell sum to at
//! most the cell's size. The counts assume nothing about which witnesses are the same
//! value, so the answer is exact when the search finishes within its bound.

use super::range::{Ranges, Rid};
use super::sets::CAP;
use rustc_hash::FxHashMap;

/// A data property of the problem: the indices of its superproperties, which need not
/// be closed, and its ranges.
#[derive(Clone, Debug, Default)]
pub struct Prop {
    pub supers: Vec<usize>,
    pub ranges: Vec<Rid>,
}

/// A data restriction on the element, over one property of the problem.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Atom {
    /// `≥ n d.R`: an existential is `≥ 1`, a value `≥ 1` of its point range
    AtLeast(usize, u64, Rid),
    /// `≤ n d.R`: a universal `∀d.R` is `≤ 0 d.¬R`
    AtMost(usize, u64, Rid),
}

impl Atom {
    /// The negation of the atom, which the at-least and at-most kinds are closed under.
    /// The negation of `≥ 0 d.R`, which always holds, is `≥ 1 d.∅`, which never does.
    /// The negation of `≤ u64::MAX d.R` is past the counts an atom holds, so it is `None`.
    pub fn negate(self) -> Option<Atom> {
        Some(match self {
            Atom::AtLeast(d, 0, _) => Atom::AtLeast(d, 1, Ranges::EMPTY),
            Atom::AtLeast(d, n, r) => Atom::AtMost(d, n - 1, r),
            Atom::AtMost(d, n, r) => Atom::AtLeast(d, n.checked_add(1)?, r),
        })
    }
}

#[derive(Clone, Debug, Default)]
pub struct Problem {
    pub props: Vec<Prop>,
    pub disjoint: Vec<(usize, usize)>,
    pub atoms: Vec<Atom>,
}

/// Why the checker gave no answer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Why {
    /// the search passed its bound on types or nodes
    Bound,
    /// the answer turns on the size of a cell the checker has not counted exactly
    Uncounted,
    /// the caller's stop flag was set: its deadline, cancellation or memory budget
    Stopped,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Answer {
    Sat,
    Unsat,
    Unknown(Why),
}

#[derive(Clone, Copy, Debug)]
pub struct Bounds {
    /// the most properties a problem may involve, since sets of them are enumerated
    pub props: usize,
    /// the most types
    pub types: usize,
    /// the most search nodes for one solve
    pub nodes: u64,
}

impl Default for Bounds {
    fn default() -> Bounds {
        Bounds {
            props: 12,
            types: 4096,
            nodes: 100_000,
        }
    }
}

/// A constraint on a sum of counts: at least or at most `n`.
#[derive(Clone, Debug)]
struct Lin {
    vars: Vec<usize>,
    at_least: bool,
    n: u128,
}

#[derive(Debug)]
enum Run {
    Sat,
    Unsat,
    Bound,
    Stopped,
}

/// How many visits to search nodes, pairs, constraints and their counts pass between
/// polls, including comparisons inside membership tests.
const SEARCH_POLL: usize = 1024;

/// How many index comparisons pass between polls while the solver relates its counts
/// to its constraints before the search.
const SCAN_POLL: usize = 1 << 16;

struct Scan<'a> {
    stop: &'a dyn Fn() -> bool,
    interval: usize,
    remaining: usize,
}

impl<'a> Scan<'a> {
    fn new(stop: &'a dyn Fn() -> bool, interval: usize) -> Self {
        Self {
            stop,
            interval,
            remaining: interval,
        }
    }

    /// Charges up to the remaining work before the next poll.
    fn step(&mut self, n: usize) -> bool {
        self.remaining -= n;
        if self.remaining != 0 {
            return false;
        }
        self.remaining = self.interval;
        (self.stop)()
    }

    /// Whether `v` is among `vars`, or `None` once the flag is set.
    fn has(&mut self, mut vars: &[usize], v: usize) -> Option<bool> {
        while !vars.is_empty() {
            // Limit even a single membership test to the work left before the next poll.
            let (chunk, rest) = vars.split_at(vars.len().min(self.remaining));
            let found = chunk.contains(&v);
            if self.step(chunk.len()) {
                return None;
            }
            if found {
                return Some(true);
            }
            vars = rest;
        }
        Some(false)
    }

    /// Whether every count of `a` is among those of `b`, or `None` once the flag is set.
    fn within(&mut self, a: &Lin, b: &Lin) -> Option<bool> {
        if self.step(1) {
            return None;
        }
        for &v in &a.vars {
            if !self.has(&b.vars, v)? {
                return Some(false);
            }
        }
        Some(true)
    }
}

/// Scoped temporary-memory reservation over a signed admission callback (`+n` reserves,
/// `-n` releases). Releases all bytes it reserved when dropped.
pub(super) struct MemScope<'a> {
    mem: &'a dyn Fn(isize) -> bool,
    held: usize,
}

impl<'a> MemScope<'a> {
    pub(super) fn new(mem: &'a dyn Fn(isize) -> bool) -> Self {
        Self { mem, held: 0 }
    }

    pub(super) fn take(&mut self, bytes: usize) -> bool {
        if bytes == 0 {
            return true;
        }
        let Ok(delta) = isize::try_from(bytes) else {
            return false;
        };
        if !(self.mem)(delta) {
            return false;
        }
        self.held = self.held.saturating_add(bytes);
        true
    }

    pub(super) fn release(&mut self, bytes: usize) {
        let drop_bytes = bytes.min(self.held);
        if drop_bytes == 0 {
            return;
        }
        self.held -= drop_bytes;
        (self.mem)(-(drop_bytes as isize));
    }
}

impl Drop for MemScope<'_> {
    fn drop(&mut self) {
        if self.held != 0 {
            (self.mem)(-(self.held as isize));
            self.held = 0;
        }
    }
}

/// Whether the integer program has a solution, by preprocessing and a bounded search.
fn solve(
    nvars: usize,
    mut cons: Vec<Lin>,
    nodes: u64,
    stop: &dyn Fn() -> bool,
    mem: &dyn Fn(isize) -> bool,
) -> Run {
    const INF: u128 = u128::MAX;
    let mut scope = MemScope::new(mem);
    // the buffers of the counts that live together: the bounds `ub` and the values
    // `val`, the live counts `vars`, and the flags `live`, `in_min`, `free` and
    // `assigned`
    let prep_bytes = nvars
        .saturating_mul(
            std::mem::size_of::<u128>() * 2
                + std::mem::size_of::<usize>()
                + std::mem::size_of::<bool>() * 4,
        )
        .saturating_add(64);
    if !scope.take(prep_bytes) {
        return Run::Stopped;
    }
    // a count fixed at zero by a maximum of zero
    let mut ub = vec![INF; nvars];
    for c in &cons {
        if !c.at_least {
            for &v in &c.vars {
                ub[v] = ub[v].min(c.n);
            }
        }
    }
    // a count that no maximum bounds can be as large as any minimum needs
    let mut live = vec![true; nvars];
    loop {
        let mut changed = false;
        let mut in_min = vec![false; nvars];
        for c in &cons {
            if c.at_least {
                for &v in &c.vars {
                    in_min[v] = true;
                }
            }
        }
        for v in 0..nvars {
            if live[v] && (!in_min[v] || ub[v] == 0) {
                live[v] = false;
                changed = true;
            }
        }
        let free: Vec<bool> = (0..nvars).map(|v| live[v] && ub[v] == INF).collect();
        let before = cons.len();
        cons.retain(|c| !(c.at_least && c.vars.iter().any(|&v| free[v])));
        for v in 0..nvars {
            if free[v] {
                live[v] = false;
            }
        }
        changed |= cons.len() != before;
        for c in &mut cons {
            let n = c.vars.len();
            c.vars.retain(|&v| live[v]);
            changed |= c.vars.len() != n;
        }
        cons.retain(|c| !(c.at_least && c.n == 0) && !(!c.at_least && c.vars.is_empty()));
        if cons.iter().any(|c| c.at_least && c.vars.is_empty()) {
            return Run::Unsat;
        }
        if !changed {
            break;
        }
    }
    let mut vars: Vec<usize> = Vec::with_capacity(live.iter().filter(|&&l| l).count());
    vars.extend((0..nvars).filter(|&v| live[v]));
    // the membership tests below read the stop flag at intervals of their comparisons,
    // since the search's polling starts only after them
    let mut scan = Scan::new(stop, SCAN_POLL);
    for &v in &vars {
        let mut most = 0;
        for c in cons.iter().filter(|c| c.at_least) {
            match scan.has(&c.vars, v) {
                None => return Run::Stopped,
                Some(true) => most = most.max(c.n),
                Some(false) => {}
            }
        }
        ub[v] = ub[v].min(most);
    }
    // each minimum whose counts are all among those of a maximum, counted first so that
    // the list is admitted and made at its size
    let mut n_pairs = 0usize;
    for ca in cons.iter().filter(|c| c.at_least) {
        for cb in cons.iter().filter(|c| !c.at_least) {
            let Some(w) = scan.within(ca, cb) else {
                return Run::Stopped;
            };
            n_pairs += usize::from(w);
        }
    }
    if !scope.take(n_pairs.saturating_mul(std::mem::size_of::<(usize, usize)>())) {
        return Run::Stopped;
    }
    let mut pairs = Vec::with_capacity(n_pairs);
    for (a, ca) in cons.iter().enumerate().filter(|(_, c)| c.at_least) {
        for (b, cb) in cons.iter().enumerate().filter(|(_, c)| !c.at_least) {
            match scan.within(ca, cb) {
                None => return Run::Stopped,
                Some(true) => pairs.push((a, b)),
                Some(false) => {}
            }
        }
    }
    if nodes != 0 && stop() {
        return Run::Stopped;
    }
    // For large cardinality bounds (`ub > 64`), use the exact algebraic Simplex +
    // Branch-and-Bound ILP solver upfront so runtime is independent of the magnitude of `n` and `m`
    // and branch visits consume only the caller's `nodes` budget.
    let has_large_bound = vars.iter().any(|&v| ub[v] > 64);
    if nodes != 0 && has_large_bound {
        return solve_algebraic(&vars, &cons, &ub, nodes, stop, &mut scope);
    }
    let mut val = vec![0u128; nvars];
    let mut assigned = vec![false; nvars];
    // Share the caller's `nodes` budget between legacy backtracking and algebraic fallback
    // so total visited search/branch nodes never exceed `nodes`.
    let search_budget = if nodes >= 2 { nodes / 2 } else { nodes };
    let mut budget = search_budget;
    let res = search(
        &vars,
        0,
        &cons,
        &pairs,
        &ub,
        &mut val,
        &mut assigned,
        &mut budget,
        &mut Scan::new(stop, SEARCH_POLL),
    );
    if matches!(res, Run::Bound) {
        let used = search_budget.saturating_sub(budget);
        let remaining = nodes.saturating_sub(used);
        if remaining > 0 {
            return solve_algebraic(&vars, &cons, &ub, remaining, stop, &mut scope);
        }
    }
    res
}

/// Solves the preprocessed data-cardinality integer linear system via exact two-phase
/// rational Simplex + Branch-and-Bound, admitting remap, constraint buffers, branch stack,
/// tableaus, and exact-integer limbs at their actual lifetimes through `scope`.
fn solve_algebraic(
    vars: &[usize],
    cons: &[Lin],
    ub: &[u128],
    nodes: u64,
    stop: &dyn Fn() -> bool,
    scope: &mut MemScope<'_>,
) -> Run {
    use super::super::dl_card::{
        IlpStatus, LinConstraint, Sense, SolveBudget, SolveHooks, solve_ilp_with_hooks,
    };

    if vars.is_empty() {
        return if cons.iter().any(|c| c.at_least && c.n > 0) {
            Run::Unsat
        } else {
            Run::Sat
        };
    }
    let nv = vars.len();
    let max_var = vars.iter().copied().max().unwrap_or(0);
    let Some(remap_bytes) = max_var
        .checked_add(1)
        .and_then(|n| n.checked_mul(std::mem::size_of::<usize>()))
    else {
        return Run::Stopped;
    };
    if !scope.take(remap_bytes) {
        return Run::Stopped;
    }
    let mut remap = vec![usize::MAX; max_var + 1];
    for (local, &orig) in vars.iter().enumerate() {
        remap[orig] = local;
    }

    // Pre-compute and admit exact `lin_cons` outer + inner term capacities before allocating.
    let ub_count = vars.iter().filter(|&&orig| ub[orig] < u128::MAX).count();
    let total_cons = cons.len().saturating_add(ub_count);
    let mut term_bytes = ub_count.saturating_mul(std::mem::size_of::<(usize, i64)>());
    for c in cons {
        let active_terms = c
            .vars
            .iter()
            .filter(|&&v| remap.get(v).copied().is_some_and(|lv| lv != usize::MAX))
            .count();
        // `unit_sum` allocates a temporary `local_vars` slice plus the `terms` Vec.
        let need = active_terms
            .saturating_mul(std::mem::size_of::<(usize, i64)>())
            .saturating_add(active_terms.saturating_mul(std::mem::size_of::<usize>()));
        term_bytes = term_bytes.saturating_add(need);
    }
    let Some(lin_bytes) = total_cons
        .checked_mul(std::mem::size_of::<LinConstraint>())
        .and_then(|b| b.checked_add(term_bytes))
    else {
        drop(remap);
        scope.release(remap_bytes);
        return Run::Stopped;
    };
    if !scope.take(lin_bytes) {
        drop(remap);
        scope.release(remap_bytes);
        return Run::Stopped;
    }

    let mut lin_cons: Vec<LinConstraint> = Vec::with_capacity(total_cons);
    for c in cons {
        let local_vars: Vec<usize> = c
            .vars
            .iter()
            .filter_map(|&v| remap.get(v).copied().filter(|&lv| lv != usize::MAX))
            .collect();
        let sense = if c.at_least { Sense::Ge } else { Sense::Le };
        lin_cons.push(LinConstraint::unit_sum(&local_vars, sense, c.n));
    }
    for (local, &orig) in vars.iter().enumerate() {
        if ub[orig] < u128::MAX {
            lin_cons.push(LinConstraint::unit_sum(&[local], Sense::Le, ub[orig]));
        }
    }
    drop(remap);
    scope.release(remap_bytes);

    struct DtHooks<'a, 'b> {
        scope: &'a mut MemScope<'b>,
        stop: &'a dyn Fn() -> bool,
    }
    impl SolveHooks for DtHooks<'_, '_> {
        fn grow(&mut self, bytes: usize) -> bool {
            self.scope.take(bytes)
        }
        fn release(&mut self, bytes: usize) {
            self.scope.release(bytes);
        }
        fn poll_work(&mut self, _units: usize) -> bool {
            (self.stop)()
        }
    }

    let budget = SolveBudget {
        max_pivots: (nodes.saturating_mul(64).min(16_384) as usize).max(64),
        max_bb_nodes: nodes.min(4096) as usize,
        ..SolveBudget::default()
    };
    let mut hooks = DtHooks { scope, stop };
    let res = match solve_ilp_with_hooks(nv, &lin_cons, budget, &mut hooks) {
        IlpStatus::Sat(_) => Run::Sat,
        IlpStatus::Unsat => Run::Unsat,
        IlpStatus::Budget => Run::Bound,
        IlpStatus::Stopped => Run::Stopped,
    };
    drop(lin_cons);
    scope.release(lin_bytes);
    res
}

/// Whether a partial assignment can still satisfy every constraint, each alone and each
/// minimum together with a maximum over a superset of its counts. A stop gives `None`.
fn feasible(
    cons: &[Lin],
    pairs: &[(usize, usize)],
    ub: &[u128],
    val: &[u128],
    assigned: &[bool],
    scan: &mut Scan<'_>,
) -> Option<bool> {
    // a minimum `a` within a maximum `b`: `a`'s sum is at most `b`'s bound less the
    // assigned counts of `b` outside `a`
    for &(a, b) in pairs {
        if scan.step(1) {
            return None;
        }
        let mut outside = 0;
        for &v in &cons[b].vars {
            if scan.step(1) {
                return None;
            }
            if assigned[v] && !scan.has(&cons[a].vars, v)? {
                outside += val[v];
            }
        }
        if cons[a].n > cons[b].n.saturating_sub(outside) {
            return Some(false);
        }
    }
    for c in cons {
        if scan.step(1) {
            return None;
        }
        let mut sum: u128 = 0;
        let mut most: u128 = 0;
        for &v in &c.vars {
            if scan.step(1) {
                return None;
            }
            if assigned[v] {
                sum += val[v];
                most += val[v];
            } else {
                most = most.saturating_add(ub[v]);
            }
        }
        let satisfies = if c.at_least { most >= c.n } else { sum <= c.n };
        if !satisfies {
            return Some(false);
        }
    }
    Some(true)
}

#[allow(clippy::too_many_arguments)]
fn search(
    vars: &[usize],
    i: usize,
    cons: &[Lin],
    pairs: &[(usize, usize)],
    ub: &[u128],
    val: &mut [u128],
    assigned: &mut [bool],
    budget: &mut u64,
    scan: &mut Scan<'_>,
) -> Run {
    if *budget == 0 {
        return Run::Bound;
    }
    if scan.step(1) {
        return Run::Stopped;
    }
    *budget -= 1;
    match feasible(cons, pairs, ub, val, assigned, scan) {
        Some(true) => {}
        Some(false) => return Run::Unsat,
        None => return Run::Stopped,
    }
    let Some(&v) = vars.get(i) else {
        return Run::Sat;
    };
    // the counts of `v` that the constraints allow given the others: at most what each
    // maximum has left, and at least what each minimum still needs beyond the most the
    // other unassigned counts give
    let mut hi = ub[v];
    let mut lo: u128 = 0;
    for c in cons {
        if scan.step(1) {
            return Run::Stopped;
        }
        match scan.has(&c.vars, v) {
            Some(true) => {}
            Some(false) => continue,
            None => return Run::Stopped,
        }
        let mut sum: u128 = 0;
        let mut rest: u128 = 0;
        for &w in &c.vars {
            if scan.step(1) {
                return Run::Stopped;
            }
            if w == v {
                continue;
            }
            if assigned[w] {
                sum += val[w];
            } else {
                rest = rest.saturating_add(ub[w]);
            }
        }
        if c.at_least {
            lo = lo.max(c.n.saturating_sub(sum.saturating_add(rest)));
        } else {
            hi = hi.min(c.n.saturating_sub(sum));
        }
    }
    let last = i + 1 == vars.len();
    assigned[v] = true;
    let mut out = Run::Unsat;
    let mut x = hi;
    while x >= lo && hi >= lo {
        val[v] = x;
        out = search(vars, i + 1, cons, pairs, ub, val, assigned, budget, scan);
        // with every other count fixed, the bounds above are exact, so one value decides
        if !matches!(out, Run::Unsat) || last || x == 0 {
            break;
        }
        x -= 1;
    }
    assigned[v] = false;
    val[v] = 0;
    out
}

/// The most steps [`ground`] takes before it leaves a problem to the search.
const GROUND_WORK: usize = 1 << 22;

/// The steps of [`ground`] between two reads of the stop flag.
const GROUND_POLL: usize = 1024;

/// Why [`ground`] ends without an answer of its own.
enum Leave {
    /// the problem is outside the ground case or past [`GROUND_WORK`], so the search
    /// decides it
    Search,
    /// the caller's stop flag was set or an admission was refused
    Stopped,
}

/// The work and the admissions of one call of [`ground`].
struct Ground<'a> {
    stop: &'a dyn Fn() -> bool,
    admit: &'a dyn Fn(usize) -> bool,
    work: usize,
}

impl Ground<'_> {
    fn spend(&mut self, n: usize) -> Result<(), Leave> {
        let before = self.work;
        self.work = before.saturating_add(n);
        if self.work > GROUND_WORK {
            return Err(Leave::Search);
        }
        if before / GROUND_POLL != self.work / GROUND_POLL && (self.stop)() {
            return Err(Leave::Stopped);
        }
        Ok(())
    }

    /// Whether the one value of `v` is a value of `x`. A size the checker has not
    /// counted leaves the problem to the search.
    fn holds(&mut self, r: &mut Ranges, v: Rid, x: Rid) -> Result<bool, Leave> {
        self.spend(1)?;
        if x == Ranges::FULL || x == v {
            return Ok(true);
        }
        if x == Ranges::EMPTY {
            return Ok(false);
        }
        let m = r
            .meet_bounded(v, x, self.admit)
            .map_err(|_| Leave::Stopped)?;
        match r
            .is_empty_bounded(m, self.admit)
            .map_err(|_| Leave::Stopped)?
        {
            Some(empty) => Ok(!empty),
            None => Err(Leave::Search),
        }
    }
}

/// Decides a problem whose minimums the named values of the element settle, as the
/// data property assertions of an individual do, without the search over counts by
/// type.
///
/// Let `P` hold a pair of a property and a value for each minimum `≥ 1 d.{v}` and each
/// property `d'` at or above `d`. Every model of the problem relates the element to the
/// values of `P`. The ranges of the properties, the disjointness of two properties and
/// the maximums only forbid values, so a problem whose `P` breaks one of them has no
/// model. When `P` breaks none and gives every other minimum its number of distinct
/// values, `P` is a model. The function tests this in time polynomial in the atoms:
/// each value of `P` lies in the ranges of its property, no value is shared by two
/// disjoint properties, each maximum counts at most its number of distinct values of `P`
/// in its range, and each minimum at least its number. Two values are the same when the
/// meet of their ranges is not empty.
///
/// `None` leaves the problem to the search: a minimum that the values of `P` do not
/// reach, which may need a value that no atom names, a meet whose size the checker has
/// not counted, or a problem past [`GROUND_WORK`] steps. The function needs no bound on
/// the number of properties, since it enumerates no set of them.
fn ground(
    r: &mut Ranges,
    p: &Problem,
    stop: &dyn Fn() -> bool,
    admit_ranges: &dyn Fn(usize) -> bool,
    mem: &dyn Fn(isize) -> bool,
) -> Option<Answer> {
    let mut g = Ground {
        stop,
        admit: admit_ranges,
        work: 0,
    };
    match ground_run(r, p, &mut g, mem) {
        Ok(sat) => Some(if sat { Answer::Sat } else { Answer::Unsat }),
        Err(Leave::Search) => None,
        Err(Leave::Stopped) => Some(Answer::Unknown(Why::Stopped)),
    }
}

/// Whether the range of a minimum holds exactly one value, which the minimum names.
fn names_one(r: &mut Ranges, x: Rid, g: &mut Ground<'_>) -> Result<bool, Leave> {
    let s = r.size_bounded(x, g.admit).map_err(|_| Leave::Stopped)?;
    Ok(s.lo == 1 && s.hi == Some(1))
}

fn ground_run(
    r: &mut Ranges,
    p: &Problem,
    g: &mut Ground<'_>,
    mem: &dyn Fn(isize) -> bool,
) -> Result<bool, Leave> {
    let np = p.props.len();
    // the minimums that name one value, and whether another minimum asks for a value
    let mut named = 0usize;
    let mut open = false;
    for a in &p.atoms {
        g.spend(1)?;
        let Atom::AtLeast(d, n, x) = *a else { continue };
        if n == 0 {
            continue;
        }
        if d >= np {
            return Err(Leave::Search);
        }
        let s = r.size_bounded(x, g.admit).map_err(|_| Leave::Stopped)?;
        if s.hi.is_some_and(|hi| hi < u128::from(n)) {
            // more values than the range holds
            return Ok(false);
        }
        if n == 1 && s.lo == 1 && s.hi == Some(1) {
            named += 1;
        } else {
            open = true;
        }
    }
    if named == 0 {
        // the element without a value satisfies every range, disjointness and maximum,
        // and a minimum that no value reaches is the search's
        return if open { Err(Leave::Search) } else { Ok(true) };
    }
    let cap = named.checked_mul(np).ok_or(Leave::Search)?;
    if cap > GROUND_WORK {
        return Err(Leave::Search);
    }
    let mut scope = MemScope::new(mem);
    let bytes = cap
        .saturating_mul(std::mem::size_of::<(usize, Rid)>())
        .saturating_add(np.saturating_mul(
            2 * std::mem::size_of::<usize>() + std::mem::size_of::<(usize, usize)>(),
        ))
        .saturating_add(named.saturating_mul(std::mem::size_of::<Rid>()))
        .saturating_add(64);
    if !scope.take(bytes) {
        return Err(Leave::Stopped);
    }
    // the pairs of `P`: each named value with every property at or above its own
    let mut pairs: Vec<(usize, Rid)> = Vec::with_capacity(cap);
    let mut seen = vec![usize::MAX; np];
    let mut stack: Vec<usize> = Vec::with_capacity(np);
    let mut round = 0usize;
    for a in &p.atoms {
        let Atom::AtLeast(d, 1, x) = *a else { continue };
        if !names_one(r, x, g)? {
            continue;
        }
        stack.clear();
        stack.push(d);
        seen[d] = round;
        while let Some(q) = stack.pop() {
            g.spend(1 + p.props[q].supers.len())?;
            pairs.push((q, x));
            for &s in &p.props[q].supers {
                if s >= np {
                    return Err(Leave::Search);
                }
                if seen[s] != round {
                    seen[s] = round;
                    stack.push(s);
                }
            }
        }
        round += 1;
    }
    g.spend(pairs.len())?;
    pairs.sort_unstable();
    pairs.dedup();
    // the pairs of each property, as a part of the sorted list
    let mut span = vec![(0usize, 0usize); np];
    let mut i = 0;
    while i < pairs.len() {
        let d = pairs[i].0;
        let mut j = i;
        while j < pairs.len() && pairs[j].0 == d {
            j += 1;
        }
        span[d] = (i, j);
        i = j;
    }
    // each value lies in the ranges of its property
    for &(d, v) in &pairs {
        for &x in &p.props[d].ranges {
            if !g.holds(r, v, x)? {
                return Ok(false);
            }
        }
    }
    // no value is shared by two disjoint properties
    for &(a, b) in &p.disjoint {
        if a >= np || b >= np {
            return Err(Leave::Search);
        }
        let (a0, a1) = span[a];
        let (b0, b1) = span[b];
        for &(_, v) in &pairs[a0..a1] {
            for &(_, w) in &pairs[b0..b1] {
                if g.holds(r, v, w)? {
                    return Ok(false);
                }
            }
        }
    }
    // each maximum counts at most its number of distinct values in its range, and each
    // other minimum at least its number
    let mut distinct: Vec<Rid> = Vec::with_capacity(named);
    let mut reached = true;
    for a in &p.atoms {
        let (d, n, x, least) = match *a {
            Atom::AtMost(d, n, x) => (d, n, x, false),
            Atom::AtLeast(_, 0, _) => continue,
            Atom::AtLeast(d, n, x) => (d, n, x, true),
        };
        if d >= np {
            return Err(Leave::Search);
        }
        if least && n == 1 && names_one(r, x, g)? {
            // the value it names is in `P`
            continue;
        }
        let (d0, d1) = span[d];
        let held = (d1 - d0) as u64;
        // the values of one property have distinct ids, and no more values than ids
        if !least && held <= n {
            g.spend(1)?;
            continue;
        }
        if least && held < n {
            g.spend(1)?;
            reached = false;
            continue;
        }
        // a minimum needs `n` distinct values and a maximum is broken by `n + 1`
        let enough = if least { n } else { n.saturating_add(1) };
        distinct.clear();
        for &(_, v) in &pairs[d0..d1] {
            if distinct.len() as u64 >= enough {
                break;
            }
            if !g.holds(r, v, x)? {
                continue;
            }
            let mut fresh = true;
            for &w in &distinct {
                if g.holds(r, v, w)? {
                    fresh = false;
                    break;
                }
            }
            if fresh {
                distinct.push(v);
            }
        }
        let full = distinct.len() as u64 >= enough;
        if !least && full {
            return Ok(false);
        }
        if least && !full {
            reached = false;
        }
    }
    if !reached {
        // `P` breaks nothing, and a minimum may need a value that no atom names
        return Err(Leave::Search);
    }
    Ok(true)
}

/// Decides the problem.
pub fn check(r: &mut Ranges, p: &Problem, b: &Bounds) -> Answer {
    check_stopping(r, p, b, &|| false)
}

/// Decides the problem, answering [`Why::Stopped`] once `stop` returns true. The flag is
/// read between cells and at intervals of [`SEARCH_POLL`] visits during search.
pub fn check_stopping(r: &mut Ranges, p: &Problem, b: &Bounds, stop: &dyn Fn() -> bool) -> Answer {
    check_bounded(r, p, b, stop, &|_| true, &|_| true)
}

#[cfg(test)]
thread_local! {
    static LAST_BOUND_CAPS: std::cell::Cell<(usize, usize, usize, usize)> =
        const { std::cell::Cell::new((0, 0, 0, 0)) };
}

/// Test-only observation of `(next.len(), next.capacity(), types.len(), types.capacity())`
/// recorded immediately before returning `Answer::Unknown(Why::Bound)`.
#[cfg(test)]
pub(crate) fn last_bound_caps() -> (usize, usize, usize, usize) {
    LAST_BOUND_CAPS.with(|c| c.get())
}

/// [`check_stopping`], also calling `admit_ranges(bytes)` before growing `r` and
/// `mem(+/-bytes)` around scoped temporary solver allocations, returning
/// [`Why::Stopped`] on refusal.
pub fn check_bounded(
    r: &mut Ranges,
    p: &Problem,
    b: &Bounds,
    stop: &dyn Fn() -> bool,
    admit_ranges: &dyn Fn(usize) -> bool,
    mem: &dyn Fn(isize) -> bool,
) -> Answer {
    if stop() {
        return Answer::Unknown(Why::Stopped);
    }
    match split(p, stop, mem) {
        Split::Whole => check_whole(r, p, b, stop, admit_ranges, mem),
        Split::Stopped => Answer::Unknown(Why::Stopped),
        Split::Parts(parts, _scope) => {
            // The parts share no property, so a model of each gives a model of all: a
            // value keeps the properties that each part relates it by. One part without
            // a model leaves the problem without one, whatever the others answer.
            let mut unknown = None;
            for part in &parts {
                match check_component(r, part, b, stop, admit_ranges, mem) {
                    Answer::Sat => {}
                    Answer::Unsat => return Answer::Unsat,
                    Answer::Unknown(Why::Stopped) => return Answer::Unknown(Why::Stopped),
                    Answer::Unknown(why) => {
                        unknown.get_or_insert(why);
                    }
                }
            }
            unknown.map_or(Answer::Sat, Answer::Unknown)
        }
    }
}

/// Decides a problem as one part: the ground case first, then the search over counts.
pub(super) fn check_whole(
    r: &mut Ranges,
    p: &Problem,
    b: &Bounds,
    stop: &dyn Fn() -> bool,
    admit_ranges: &dyn Fn(usize) -> bool,
    mem: &dyn Fn(isize) -> bool,
) -> Answer {
    if let Some(answer) = ground(r, p, stop, admit_ranges, mem) {
        return answer;
    }
    check_counted(r, p, b, stop, admit_ranges, mem)
}

/// One component separated from a larger problem. A shared witness
/// can settle an isolated property without splitting its ranges into cells.
pub(in crate::classify) fn check_component(
    r: &mut Ranges,
    p: &Problem,
    b: &Bounds,
    stop: &dyn Fn() -> bool,
    admit_ranges: &dyn Fn(usize) -> bool,
    mem: &dyn Fn(isize) -> bool,
) -> Answer {
    if stop() {
        return Answer::Unknown(Why::Stopped);
    }
    if let [prop] = p.props.as_slice()
        && p.disjoint.is_empty()
        && prop.supers.iter().all(|&d| d == 0)
    {
        match single_witness(r, prop, &p.atoms, stop, admit_ranges) {
            Ok(true) => return Answer::Sat,
            Ok(false) => return Answer::Unsat,
            Err(Leave::Stopped) => return Answer::Unknown(Why::Stopped),
            Err(Leave::Search) => {}
        }
    }
    check_whole(r, p, b, stop, admit_ranges, mem)
}

/// Try one witness for all minima on an isolated property. Only functionality
/// makes an empty intersection a clash. Otherwise the counted search can
/// choose different values for different minima.
fn single_witness(
    r: &mut Ranges,
    prop: &Prop,
    atoms: &[Atom],
    stop: &dyn Fn() -> bool,
    admit: &dyn Fn(usize) -> bool,
) -> Result<bool, Leave> {
    let mut scan = Scan::new(stop, SPLIT_POLL);
    let mut allowed = Ranges::FULL;
    let mut functional = false;
    let mut required = false;
    for &a in atoms {
        if scan.step(1) {
            return Err(Leave::Stopped);
        }
        let x = match a {
            Atom::AtLeast(0, 1, x) => {
                required = true;
                x
            }
            Atom::AtMost(0, 0, x) => r.not_bounded(x, admit).map_err(|_| Leave::Stopped)?,
            Atom::AtMost(0, 1, Ranges::FULL) => {
                functional = true;
                continue;
            }
            Atom::AtMost(0, ..) | Atom::AtLeast(0, 0, _) => continue,
            _ => return Err(Leave::Search),
        };
        allowed = r
            .meet_bounded(allowed, x, admit)
            .map_err(|_| Leave::Stopped)?;
    }
    if !required {
        return Ok(true);
    }
    for &x in &prop.ranges {
        if scan.step(1) {
            return Err(Leave::Stopped);
        }
        allowed = r
            .meet_bounded(allowed, x, admit)
            .map_err(|_| Leave::Stopped)?;
    }
    match r
        .is_empty_bounded(allowed, admit)
        .map_err(|_| Leave::Stopped)?
    {
        Some(false) => Ok(true),
        Some(true) if functional => Ok(false),
        _ => Err(Leave::Search),
    }
}

/// The steps of [`split`] between two reads of the stop flag.
const SPLIT_POLL: usize = 32;

/// How [`split`] leaves a problem.
enum Split<'a> {
    /// one part holds every property, or an index is out of range, so the problem is
    /// decided as it stands
    Whole,
    /// the caller's stop flag was set or an admission was refused
    Stopped,
    /// the parts that hold an atom, in the order of their first property, with the
    /// admission of their copies
    Parts(Vec<Problem>, MemScope<'a>),
}

/// The least property index in each connected component. The caller admits
/// one index per property. Invalid references leave the problem unsplit.
pub(in crate::classify) fn components<E>(
    props: &[Prop],
    disjoint: &[(usize, usize)],
    mut tick: impl FnMut() -> Result<(), E>,
) -> Result<Vec<usize>, E> {
    fn find<E>(
        root: &mut [usize],
        mut x: usize,
        tick: &mut impl FnMut() -> Result<(), E>,
    ) -> Result<usize, E> {
        while root[x] != x {
            tick()?;
            root[x] = root[root[x]];
            x = root[x];
        }
        Ok(x)
    }
    let mut root = Vec::with_capacity(props.len());
    for i in 0..props.len() {
        tick()?;
        root.push(i);
    }
    let supers = props
        .iter()
        .enumerate()
        .flat_map(|(i, p)| p.supers.iter().map(move |&j| (i, j)));
    for (x, y) in supers.chain(disjoint.iter().copied()) {
        tick()?;
        if x >= props.len() || y >= props.len() {
            root.fill(0);
            return Ok(root);
        }
        let a = find(&mut root, x, &mut tick)?;
        let b = find(&mut root, y, &mut tick)?;
        root[a.max(b)] = a.min(b);
    }
    for i in 0..root.len() {
        tick()?;
        root[i] = find(&mut root, i, &mut tick)?;
    }
    Ok(root)
}

/// Splits a problem into the parts that no superproperty and no disjointness connect.
///
/// A range, a disjointness, a minimum and a maximum each read the values of the
/// properties of one part alone, and the sets of properties that relate a value are
/// closed upward within a part. The problem therefore has a model exactly when each
/// part has one. The search enumerates sets of the properties of one problem, so
/// independent properties cost their sum in place of their product. A part without an
/// atom has the model without a value and is left out.
fn split<'a>(p: &Problem, stop: &dyn Fn() -> bool, mem: &'a dyn Fn(isize) -> bool) -> Split<'a> {
    let np = p.props.len();
    if np < 2 {
        return Split::Whole;
    }
    let mut scope = MemScope::new(mem);
    // the root and the local index of each property, and the part of each root
    if !scope.take(np.saturating_mul(3 * std::mem::size_of::<usize>())) {
        return Split::Stopped;
    }
    let mut scan = Scan::new(stop, SPLIT_POLL);
    let Ok(root) = components(&p.props, &p.disjoint, || {
        if scan.step(1) { Err(()) } else { Ok(()) }
    }) else {
        return Split::Stopped;
    };
    if root.iter().all(|&x| x == 0) {
        return Split::Whole;
    }
    // the parts with an atom, numbered in the order of their roots
    let mut part_of = vec![usize::MAX; np];
    let mut holds = 0usize;
    for a in &p.atoms {
        if scan.step(1) {
            return Split::Stopped;
        }
        let (Atom::AtLeast(d, ..) | Atom::AtMost(d, ..)) = *a;
        if d >= np {
            return Split::Whole;
        }
        if part_of[root[d]] == usize::MAX {
            part_of[root[d]] = 0;
            holds += 1;
        }
    }
    let mut next = 0usize;
    for slot in part_of.iter_mut() {
        if scan.step(1) {
            return Split::Stopped;
        }
        if *slot != usize::MAX {
            *slot = next;
            next += 1;
        }
    }
    // how many properties, pairs and atoms each part holds, so that each copy is
    // admitted and made at its size
    if !scope.take(holds.saturating_mul(std::mem::size_of::<[usize; 3]>())) {
        return Split::Stopped;
    }
    let mut sizes = vec![[0usize; 3]; holds];
    // the copies hold each property, pair and atom of the problem at most once
    let mut bytes = holds
        .saturating_mul(std::mem::size_of::<Problem>())
        .saturating_add(
            p.disjoint
                .len()
                .saturating_mul(std::mem::size_of::<(usize, usize)>()),
        )
        .saturating_add(p.atoms.len().saturating_mul(std::mem::size_of::<Atom>()));
    for (i, q) in p.props.iter().enumerate() {
        if scan.step(1) {
            return Split::Stopped;
        }
        let k = part_of[root[i]];
        if k == usize::MAX {
            continue;
        }
        sizes[k][0] += 1;
        bytes = bytes
            .saturating_add(std::mem::size_of::<Prop>())
            .saturating_add(q.supers.len().saturating_mul(std::mem::size_of::<usize>()))
            .saturating_add(q.ranges.len().saturating_mul(std::mem::size_of::<Rid>()));
    }
    for &(x, _) in &p.disjoint {
        if scan.step(1) {
            return Split::Stopped;
        }
        let k = part_of[root[x]];
        if k != usize::MAX {
            sizes[k][1] += 1;
        }
    }
    for a in &p.atoms {
        if scan.step(1) {
            return Split::Stopped;
        }
        let (Atom::AtLeast(d, ..) | Atom::AtMost(d, ..)) = *a;
        sizes[part_of[root[d]]][2] += 1;
    }
    if !scope.take(bytes) {
        return Split::Stopped;
    }
    let mut parts: Vec<Problem> = Vec::with_capacity(holds);
    for size in &sizes {
        if scan.step(1) {
            return Split::Stopped;
        }
        parts.push(Problem {
            props: Vec::with_capacity(size[0]),
            disjoint: Vec::with_capacity(size[1]),
            atoms: Vec::with_capacity(size[2]),
        });
    }
    let mut local = vec![usize::MAX; np];
    for i in 0..np {
        if scan.step(1) {
            return Split::Stopped;
        }
        let k = part_of[root[i]];
        if k != usize::MAX {
            local[i] = parts[k].props.len();
            parts[k].props.push(Prop::default());
        }
    }
    for i in 0..np {
        let k = part_of[root[i]];
        if k == usize::MAX {
            continue;
        }
        let q = &p.props[i];
        let mut supers = Vec::with_capacity(q.supers.len());
        for &s in &q.supers {
            if scan.step(1) {
                return Split::Stopped;
            }
            supers.push(local[s]);
        }
        let mut ranges = Vec::with_capacity(q.ranges.len());
        for &x in &q.ranges {
            if scan.step(1) {
                return Split::Stopped;
            }
            ranges.push(x);
        }
        parts[k].props[local[i]] = Prop { supers, ranges };
    }
    for &(x, y) in &p.disjoint {
        if scan.step(1) {
            return Split::Stopped;
        }
        let k = part_of[root[x]];
        if k != usize::MAX {
            parts[k].disjoint.push((local[x], local[y]));
        }
    }
    for a in &p.atoms {
        if scan.step(1) {
            return Split::Stopped;
        }
        let moved = match *a {
            Atom::AtLeast(d, n, x) => (d, Atom::AtLeast(local[d], n, x)),
            Atom::AtMost(d, n, x) => (d, Atom::AtMost(local[d], n, x)),
        };
        parts[part_of[root[moved.0]]].atoms.push(moved.1);
    }
    Split::Parts(parts, scope)
}

/// [`check_bounded`] by the search over counts by type alone, which decides every
/// problem within its bounds and which the tests compare [`ground`] with.
pub fn check_counted(
    r: &mut Ranges,
    p: &Problem,
    b: &Bounds,
    stop: &dyn Fn() -> bool,
    admit_ranges: &dyn Fn(usize) -> bool,
    mem: &dyn Fn(isize) -> bool,
) -> Answer {
    let np = p.props.len();
    // sets of properties are bit sets of a u64
    if np > b.props.min(63) {
        return Answer::Unknown(Why::Bound);
    }
    // Sizes saturate at 2^63, which is exact only while the counts asked for stay below
    // it. The model's cardinalities are 32-bit, so only a caller's own numbers reach it.
    let demand: u128 = p
        .atoms
        .iter()
        .map(|a| match *a {
            Atom::AtLeast(_, n, _) | Atom::AtMost(_, n, _) => u128::from(n) + 1,
        })
        .sum();
    if demand >= CAP {
        return Answer::Unknown(Why::Uncounted);
    }
    let mut scope = MemScope::new(mem);
    let total_range_refs: usize = p
        .props
        .iter()
        .map(|q| q.ranges.len())
        .sum::<usize>()
        .saturating_add(p.atoms.len());
    let map_buckets = super::range::map_buckets_for(total_range_refs);
    let index_backing = if map_buckets == 0 {
        0
    } else {
        map_buckets
            .saturating_mul(std::mem::size_of::<(Rid, usize)>() + 1)
            .saturating_add(16)
    };
    let init_est = np
        .saturating_mul(std::mem::size_of::<u64>())
        .saturating_add(total_range_refs.saturating_mul(std::mem::size_of::<Rid>()))
        .saturating_add(index_backing)
        .saturating_add(std::mem::size_of::<(Rid, Vec<bool>)>())
        .saturating_add(64);
    if !scope.take(init_est) {
        return Answer::Unknown(Why::Stopped);
    }
    // upward closure of the hierarchy
    let mut up: Vec<u64> = (0..np).map(|i| 1u64 << i).collect();
    loop {
        let mut changed = false;
        for i in 0..np {
            let mut m = up[i];
            for &s in &p.props[i].supers {
                m |= up[s];
            }
            if m != up[i] {
                up[i] = m;
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    // the distinct ranges involved, by index; preallocated to the admitted capacities
    let mut ranges: Vec<Rid> = Vec::with_capacity(total_range_refs);
    let mut index: FxHashMap<Rid, usize> =
        FxHashMap::with_capacity_and_hasher(total_range_refs, Default::default());
    let atom_ranges = p.atoms.iter().map(|a| {
        let (Atom::AtLeast(_, _, x) | Atom::AtMost(_, _, x)) = *a;
        x
    });
    for x in p
        .props
        .iter()
        .flat_map(|q| q.ranges.iter().copied())
        .chain(atom_ranges)
    {
        index.entry(x).or_insert_with(|| {
            ranges.push(x);
            ranges.len() - 1
        });
    }
    // The cells, each with the side of every range it lies on, which its construction
    // decides: whether a cell is within a range never rests on comparing ids. Cells of
    // different parents are disjoint, so no two are the same set.
    let mut cells: Vec<(Rid, Vec<bool>)> = vec![(Ranges::FULL, Vec::new())];
    let mut cells_scope = MemScope::new(mem);
    for (step, &x) in ranges.iter().enumerate() {
        if stop() {
            return Answer::Unknown(Why::Stopped);
        }
        let Ok(nx) = r.not_bounded(x, admit_ranges) else {
            return Answer::Unknown(Why::Stopped);
        };
        let next_cap = cells.len().saturating_mul(2).min(b.types);
        let next_est = next_cap
            .saturating_mul(std::mem::size_of::<(Rid, Vec<bool>)>() + step.saturating_add(1));
        let mut next_scope = MemScope::new(mem);
        if !next_scope.take(next_est) {
            return Answer::Unknown(Why::Stopped);
        }
        let mut next = Vec::with_capacity(next_cap);
        for (c, sides) in &cells {
            let Ok(p_in) = r.meet_bounded(*c, x, admit_ranges) else {
                return Answer::Unknown(Why::Stopped);
            };
            let Ok(p_out) = r.meet_bounded(*c, nx, admit_ranges) else {
                return Answer::Unknown(Why::Stopped);
            };
            for (part, inside) in [(p_in, true), (p_out, false)] {
                let Ok(empty) = r.is_empty_bounded(part, admit_ranges) else {
                    return Answer::Unknown(Why::Stopped);
                };
                if empty != Some(true) {
                    if next.len() == b.types {
                        #[cfg(test)]
                        LAST_BOUND_CAPS.with(|c| c.set((next.len(), next.capacity(), 0, 0)));
                        return Answer::Unknown(Why::Bound);
                    }
                    let mut s = Vec::with_capacity(step + 1);
                    s.extend_from_slice(sides);
                    s.push(inside);
                    next.push((part, s));
                }
            }
        }
        cells = next;
        cells_scope = next_scope;
    }
    let within = |ci: usize, x: Rid| cells[ci].1[index[&x]];
    // the upward-closed sets of properties without a disjoint pair
    let sets_cap = 1usize.checked_shl(np as u32).unwrap_or(usize::MAX);
    let sets_est = sets_cap.saturating_mul(std::mem::size_of::<u64>());
    if !scope.take(sets_est) {
        return Answer::Unknown(Why::Stopped);
    }
    let mut sets = Vec::with_capacity(sets_cap);
    for s in 1u64..(1 << np) {
        let closed = (0..np).all(|i| s & (1 << i) == 0 || s & up[i] == up[i]);
        let apart = p
            .disjoint
            .iter()
            .all(|&(x, y)| s & (1 << x) == 0 || s & (1 << y) == 0);
        if closed && apart {
            sets.push(s);
        }
    }
    if cells.len().saturating_mul(sets.len()) > b.types.saturating_mul(64) {
        return Answer::Unknown(Why::Bound);
    }
    let types_cap = cells.len().saturating_mul(sets.len()).min(b.types);
    let types_est = types_cap.saturating_mul(std::mem::size_of::<(usize, u64)>());
    if !scope.take(types_est) {
        return Answer::Unknown(Why::Stopped);
    }
    let mut types = Vec::with_capacity(types_cap);
    for ci in 0..cells.len() {
        for &s in &sets {
            let ok = (0..np)
                .filter(|i| s & (1 << i) != 0)
                .all(|i| p.props[i].ranges.iter().all(|&x| within(ci, x)));
            if ok {
                if types.len() == b.types {
                    #[cfg(test)]
                    LAST_BOUND_CAPS.with(|c| c.set((0, 0, types.len(), types.capacity())));
                    return Answer::Unknown(Why::Bound);
                }
                types.push((ci, s));
            }
        }
    }
    let cons_est = p
        .atoms
        .len()
        .saturating_add(cells.len())
        .saturating_mul(
            std::mem::size_of::<Lin>() + types.len().saturating_mul(std::mem::size_of::<usize>()),
        )
        .saturating_add(cells.len().saturating_mul(
            std::mem::size_of::<Rid>()
                + std::mem::size_of::<super::sets::Size>()
                + std::mem::size_of::<usize>(),
        ));
    if !scope.take(cons_est) {
        return Answer::Unknown(Why::Stopped);
    }
    let mut cons = Vec::with_capacity(p.atoms.len());
    for a in &p.atoms {
        let (Atom::AtLeast(d, n, x) | Atom::AtMost(d, n, x)) = *a;
        let nvars = types
            .iter()
            .filter(|&&(ci, s)| s & (1 << d) != 0 && within(ci, x))
            .count();
        let mut vars = Vec::with_capacity(nvars);
        for (t, &(ci, s)) in types.iter().enumerate() {
            if s & (1 << d) != 0 && within(ci, x) {
                vars.push(t);
            }
        }
        cons.push(Lin {
            vars,
            at_least: matches!(a, Atom::AtLeast(..)),
            n: u128::from(n),
        });
    }
    let mut cell_counts = vec![0usize; cells.len()];
    for &(ci, _) in &types {
        cell_counts[ci] += 1;
    }
    let mut by_cell: Vec<Vec<usize>> = cell_counts.into_iter().map(Vec::with_capacity).collect();
    for (t, (ci, _)) in types.iter().enumerate() {
        by_cell[*ci].push(t);
    }
    let cells: Vec<Rid> = cells.into_iter().map(|(c, _)| c).collect();
    drop(cells_scope);
    let mut sizes = Vec::with_capacity(cells.len());
    for &c in &cells {
        let Ok(s) = r.size_bounded(c, admit_ranges) else {
            return Answer::Unknown(Why::Stopped);
        };
        sizes.push(s);
    }
    let exact = sizes.iter().all(|s| s.is_exact());
    let cons_clone_bytes: usize = cons
        .iter()
        .map(|c| std::mem::size_of::<Lin>() + c.vars.len() * std::mem::size_of::<usize>())
        .sum::<usize>()
        .saturating_add(
            by_cell
                .iter()
                .map(|v| std::mem::size_of::<Lin>() + v.len() * std::mem::size_of::<usize>())
                .sum(),
        );
    let with_caps = |cap: &dyn Fn(usize) -> Option<u128>| {
        let mut cap_scope = MemScope::new(mem);
        if !cap_scope.take(cons_clone_bytes) {
            return Run::Stopped;
        }
        let mut all = Vec::with_capacity(cons.len() + by_cell.len());
        all.extend(cons.iter().cloned());
        for (ci, vars) in by_cell.iter().enumerate() {
            if let Some(n) = cap(ci) {
                all.push(Lin {
                    vars: vars.clone(),
                    at_least: false,
                    n,
                });
            }
        }
        solve(types.len(), all, b.nodes, stop, mem)
    };
    // at most the upper bound of each cell: unsatisfiable here is unsatisfiable
    let opt = with_caps(&|ci| sizes[ci].hi);
    match opt {
        Run::Unsat => return Answer::Unsat,
        Run::Stopped => return Answer::Unknown(Why::Stopped),
        _ => {}
    }
    if exact {
        return match opt {
            Run::Sat => Answer::Sat,
            _ => Answer::Unknown(Why::Bound),
        };
    }
    // at most the lower bound: satisfiable here is satisfiable
    let pes = with_caps(&|ci| (sizes[ci].lo < CAP).then_some(sizes[ci].lo));
    match (opt, pes) {
        (_, Run::Sat) => Answer::Sat,
        (_, Run::Stopped) => Answer::Unknown(Why::Stopped),
        (Run::Bound, _) | (_, Run::Bound) => Answer::Unknown(Why::Bound),
        _ => Answer::Unknown(Why::Uncounted),
    }
}

#[cfg(test)]
mod tests {
    use super::{Lin, Run, SEARCH_POLL, Scan, solve};
    use proptest::prelude::*;

    fn brute(nvars: usize, cons: &[Lin], most: u128) -> bool {
        let mut x = vec![0u128; nvars];
        loop {
            let ok = cons.iter().all(|c| {
                let s: u128 = c.vars.iter().map(|&v| x[v]).sum();
                if c.at_least { s >= c.n } else { s <= c.n }
            });
            if ok {
                return true;
            }
            let mut i = 0;
            loop {
                if i == nvars {
                    return false;
                }
                if x[i] < most {
                    x[i] += 1;
                    break;
                }
                x[i] = 0;
                i += 1;
            }
        }
    }

    fn arb_lin(nvars: usize) -> impl Strategy<Value = Lin> {
        (
            proptest::collection::btree_set(0..nvars, 0..=nvars),
            any::<bool>(),
            0u128..=6,
        )
            .prop_map(|(vars, at_least, n)| Lin {
                vars: vars.into_iter().collect(),
                at_least,
                n,
            })
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(2000))]

        /// The search with its pruning against enumeration. A solution, if any, has one
        /// whose counts are each at most the largest minimum, since lowering a count that
        /// no tight minimum needs keeps every constraint.
        #[test]
        fn solve_matches_enumeration(
            (nvars, cons) in (1usize..=4).prop_flat_map(|n| (Just(n), proptest::collection::vec(arb_lin(n), 0..=5)))
        ) {
            let most = cons.iter().filter(|c| c.at_least).map(|c| c.n).max().unwrap_or(0);
            let want = brute(nvars, &cons, most);
            let got = match solve(nvars, cons.clone(), 1_000_000, &|| false, &|_| true) {
                Run::Sat => true,
                Run::Unsat => false,
                Run::Bound | Run::Stopped => panic!("bound on a small system"),
            };
            prop_assert_eq!(got, want);
        }
    }

    const WIDE: usize = 2 * 1024 - 1;

    fn stop_during_feasibility(
        cons: &[Lin],
        pairs: &[(usize, usize)],
        limits: &crate::classify::Limits,
        stop_at: usize,
        trip: impl Fn(),
        expected: crate::classify::Error,
    ) {
        use crate::classify::poll;
        use std::cell::Cell;

        let polls = Cell::new(0);
        let error = Cell::new(None);
        let stop = || {
            let result = poll(limits);
            let count = polls.get() + 1;
            polls.set(count);
            if count + 1 == stop_at {
                assert_eq!(result, Ok(()));
                trip();
            }
            let stopped = result.is_err();
            error.set(result.err());
            stopped
        };

        let mut val = vec![0; WIDE + 1];
        let mut assigned = vec![false; WIDE + 1];
        // This assigned count is the last term of the maximum in the paired fixture.
        val[WIDE] = 1;
        assigned[WIDE] = true;
        let mut budget = 1;
        let result = super::search(
            &[],
            0,
            cons,
            pairs,
            &vec![1; WIDE + 1],
            &mut val,
            &mut assigned,
            &mut budget,
            &mut Scan::new(&stop, SEARCH_POLL),
        );
        assert!(
            matches!(result, Run::Stopped),
            "the feasibility scan must stop the search"
        );
        assert_eq!(budget, 0, "the stop occurs inside the only search node");
        assert_eq!(
            polls.get(),
            stop_at,
            "the search stops at the requested poll"
        );
        assert_eq!(error.into_inner(), Some(expected));
    }

    #[test]
    fn feasibility_polls_cancellation_inside_one_membership_scan() {
        use crate::classify::{Error, Limits};
        use std::sync::{
            Arc,
            atomic::{AtomicBool, Ordering},
        };

        let flag = Arc::new(AtomicBool::new(false));
        let reader = flag.clone();
        let limits = Limits {
            cancelled: Some(Arc::new(move || reader.load(Ordering::Relaxed))),
            ..Limits::default()
        };
        let cons = [
            Lin {
                vars: (0..WIDE).collect(),
                at_least: true,
                n: 2,
            },
            Lin {
                vars: (0..=WIDE).collect(),
                at_least: false,
                n: 2,
            },
        ];
        // Two polls occur while visiting the maximum's counts. Two more must occur
        // inside the last count's membership test before the pair can fail feasibility.
        stop_during_feasibility(
            &cons,
            &[(0, 1)],
            &limits,
            4,
            || flag.store(true, Ordering::Relaxed),
            Error::Cancelled,
        );
    }

    #[test]
    fn feasibility_polls_deadline_inside_one_constraint_scan() {
        use crate::classify::{Error, Limits, admission_test::TestDeadline};

        let clock = TestDeadline::future();
        let limits = Limits {
            deadline: Some(clock.instant()),
            ..Limits::default()
        };
        // The node, constraint and its counts give exactly 2,048 visits. The second
        // poll must observe the expiry before the constraint can pass.
        let cons = [Lin {
            vars: (0..WIDE - 1).collect(),
            at_least: true,
            n: 1,
        }];
        stop_during_feasibility(&cons, &[], &limits, 2, || clock.expire(), Error::Timeout);
    }

    /// The solver admits every buffer it makes before it makes it: a minimum and a
    /// maximum over the same 64 counts, and three of each over nested sets, whose pairs
    /// fill the pair list.
    #[test]
    fn the_solver_admits_its_scratch_before_it_makes_it() {
        use crate::classify::numeric::tests::{admit_add, admit_begin, admit_end, measure};
        let all: Vec<usize> = (0..64).collect();
        let cases = [
            vec![
                Lin {
                    vars: all.clone(),
                    at_least: true,
                    n: 1,
                },
                Lin {
                    vars: all.clone(),
                    at_least: false,
                    n: 5,
                },
            ],
            (0..6)
                .map(|i| Lin {
                    vars: (0..64 - i).collect(),
                    at_least: i % 2 == 0,
                    n: 3,
                })
                .collect(),
        ];
        for cons in cases {
            let mem = |d: isize| {
                admit_add(d);
                true
            };
            admit_begin();
            let (run, _) = measure(|| solve(64, cons, 1_000_000, &|| false, &mem));
            let (admitted, over) = admit_end();
            assert!(matches!(run, Run::Sat), "a satisfiable system");
            assert!(admitted > 0);
            assert_eq!(over, 0, "{over} live bytes past the {admitted} admitted");
        }
    }

    /// The solver reads the stop flag while it counts its pairs and while it fills them,
    /// before the search polls. Four minimums and 64 maximums over the same 64 counts
    /// leave the bounding of the counts under one interval of the flag, about 16,000
    /// comparisons, and charge each pair pass about a million. A budget of zero nodes
    /// keeps the search from reading the flag, and the pair list's admission tells the count
    /// from the fill, so the polls before it are the count's and those after it the
    /// fill's. The two passes test the same pairs and poll about as often.
    #[test]
    fn the_solver_polls_while_it_pairs_its_constraints() {
        use std::cell::Cell;
        const N: usize = 64;
        let mut cons: Vec<Lin> = (0..4)
            .map(|_| Lin {
                vars: (0..N).collect(),
                at_least: true,
                n: 2,
            })
            .collect();
        cons.extend((0..64).map(|_| Lin {
            vars: (0..N).collect(),
            at_least: false,
            n: 1_000_000,
        }));
        // the number of reservations made at each poll of a run that never stops
        let takes = Cell::new(0usize);
        let at_poll = std::cell::RefCell::new(Vec::new());
        let never = || {
            at_poll.borrow_mut().push(takes.get());
            false
        };
        let mem = |d: isize| {
            if d > 0 {
                takes.set(takes.get() + 1);
            }
            true
        };
        let run = solve(N, cons.clone(), 0, &never, &mem);
        assert!(matches!(run, Run::Bound), "zero nodes bound the search");
        let at_poll = at_poll.into_inner();
        // before the pair list's reservation the scratch is the only one, after it two
        let before = at_poll.iter().filter(|&&t| t == 1).count();
        let fill = at_poll.iter().filter(|&&t| t == 2).count();
        assert_eq!(before + fill, at_poll.len());
        assert!(
            before >= 2 && fill >= 2 && before.abs_diff(fill) <= 1,
            "polls {before} in the count and {fill} in the fill"
        );
        // the first and last polls of the count and of the fill
        for at in [1, before, before + 1, at_poll.len()] {
            let calls = Cell::new(0usize);
            let stop = || {
                calls.set(calls.get() + 1);
                calls.get() >= at
            };
            let held = Cell::new(0isize);
            let mem = |d: isize| {
                held.set(held.get() + d);
                true
            };
            let run = solve(N, cons.clone(), 0, &stop, &mem);
            assert!(
                matches!(run, Run::Stopped),
                "a stop at poll {at} propagates"
            );
            assert_eq!(
                calls.get(),
                at,
                "the solver returns at the poll that stops it"
            );
            assert_eq!(held.get(), 0, "the reservations are released");
        }
    }

    /// P1 #10 & P2 #2 regression: the algebraic branch-and-bound path admits its peak
    /// scratch (including branch stack and tableaus) before allocation, refuses cleanly
    /// below peak, releases everything on return, and respects nonzero small node bounds.
    #[test]
    fn algebraic_branching_admits_peak_and_respects_small_node_bounds() {
        use crate::classify::numeric::tests::{admit_add, admit_begin, admit_end, measure};
        use std::cell::Cell;

        // Odd-parity system over 3 variables with large bound 100_001: forces branching!
        let branching_cons = vec![
            Lin {
                vars: vec![0, 1],
                at_least: true,
                n: 100_001,
            },
            Lin {
                vars: vec![0, 1],
                at_least: false,
                n: 100_001,
            },
            Lin {
                vars: vec![1, 2],
                at_least: true,
                n: 100_001,
            },
            Lin {
                vars: vec![1, 2],
                at_least: false,
                n: 100_001,
            },
            Lin {
                vars: vec![0, 2],
                at_least: true,
                n: 100_001,
            },
            Lin {
                vars: vec![0, 2],
                at_least: false,
                n: 100_001,
            },
        ];

        // 1. Nonzero small node bound `nodes = 1` must hit `Run::Bound` (not silently raise to 64).
        let bounded_one = solve(3, branching_cons.clone(), 1, &|| false, &|_| true);
        assert!(
            matches!(bounded_one, Run::Bound),
            "nodes=1 must respect the 1-node limit on odd parity branching, got {bounded_one:?}"
        );

        // 2. Under the counting allocator, full branching refutation admits its peak with zero overrun.
        let peak = Cell::new(0usize);
        let live = Cell::new(0usize);
        let mem = |d: isize| {
            admit_add(d);
            if d >= 0 {
                let next = live.get().saturating_add(d as usize);
                live.set(next);
                if next > peak.get() {
                    peak.set(next);
                }
            } else {
                live.set(live.get().saturating_sub(d.unsigned_abs()));
            }
            true
        };
        let cons_for_measure = branching_cons.clone();
        admit_begin();
        let (run, _) = measure(|| solve(3, cons_for_measure, 1_000, &|| false, &mem));
        let (admitted, over) = admit_end();
        assert!(matches!(run, Run::Unsat), "odd parity must refute: {run:?}");
        assert!(admitted > 0);
        assert_eq!(
            live.get(),
            0,
            "all reservations released after branching solve"
        );
        assert_eq!(
            over, 0,
            "{over} live bytes past the {admitted} admitted during branching"
        );

        // 3. Tightening the cap below peak refuses cleanly with `Run::Stopped` and releases all bytes.
        let cap = peak.get() / 2;
        let held = Cell::new(0usize);
        let tight = |d: isize| {
            if d >= 0 {
                let next = held.get().saturating_add(d as usize);
                if next > cap {
                    return false;
                }
                held.set(next);
                true
            } else {
                held.set(held.get().saturating_sub(d.unsigned_abs()));
                true
            }
        };
        let refused = solve(3, branching_cons, 1_000, &|| false, &tight);
        assert!(
            matches!(refused, Run::Stopped),
            "cap {cap} below peak {} must return Run::Stopped, got {refused:?}",
            peak.get()
        );
        assert_eq!(held.get(), 0, "all reservations released on refusal");
    }
}
