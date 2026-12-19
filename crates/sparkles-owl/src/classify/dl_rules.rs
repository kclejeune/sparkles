//! The rules of roadmap item 603's Tier D for ALCHIQ: Hyper, Eq, Ineq, Factor, Succ and Pred
//! of the calculus of Bate, Motik, Cuenca Grau, Tena Cucala, Simančík and Horrocks (JAIR
//! 2018, Table 2), over the saturation's contexts, beside the EL rules.
//!
//! A context's units `→ A(x)` are its subsumers, and the EL rules are Hyper, Succ and Pred
//! on units: told subsumers, conjunctions and disjointness are Hyper with Horn clauses, an
//! existential restriction is Hyper and Succ with the cautious strategy, whose successor is
//! the context of its filler with the role's range, and the propagation of negative
//! existential restrictions over backward links is Hyper and Pred. The rules here are the
//! rest: Hyper on the clauses that are not units and with the clauses that have two or more
//! disjuncts, the universal restrictions over both the successors and the predecessor,
//! the at-most restrictions and the qualified roles that they count by, disjoint roles,
//! the equality rules, Succ for the literals over successor terms, with the markers
//! `A → A` of the atoms that may hold of a successor, and Pred of the clauses over the
//! predecessor.
//!
//! A context's store holds its clauses that are not units, and is allocated with the first
//! one. Its units serve as premises in place, so the store needs no copy of them: a unit
//! existential restriction e holds `R_e(x, f_e(x))` and the atoms of its EL successor's core
//! over `f_e(x)`. An existential restriction e that a context holds as a unit has the EL
//! rules' successor, and the context sends it the markers of the atoms its clauses give
//! `f_e(x)`. A context whose clause has e only conditionally registers with e's
//! hypothetical successor `h_e`, a context with the empty core, and sends it every marker
//! it needs for e. Once it has, `h_e` takes every later marker for e too, so that one edge
//! for `f_e` holds every atom that may hold of the successor, which the Succ rule's
//! condition asks. A context answers its predecessors, those of its backward links and
//! those that registered, with the clauses whose head is over the predecessor alone, which
//! each predecessor resolves with its own clauses over `f_e(x)`.
//!
//! A role atom over the predecessor in a body, `s(y, x)`, is the marker of that atom that
//! the paper's Succ rule would send, resolved in place: the predecessor resolves it with
//! its own role literals over the successor term. The roles of literals are the index's
//! roles, read through the hierarchy, and the qualified roles `S_B` of the at-most
//! restrictions (DL4 of Table 1), numbered above them, which only themselves are below.
//!
//! Every rule reads only its own context's state and sends conclusions to itself, to the
//! successors it registered with or to the predecessors it holds, as the EL rules do.

use super::dl_clause::{
    Clause, EQ, F, Lit, Lits, Made, NE, RL, RTerm, RY, Store, Table, Term, X, XL, XLit, Y,
    admit_lit, hash_table_bytes, map_vec_bytes_poll, map_vec_push, map_vec_push_bound,
    next_hash_table_bytes, next_vec_cap, set_insert_bound, set_insert_delta, vec_grow_bound,
    vec_push_delta,
};
use super::index::{
    BOTTOM, Ex, Index, Node, POLL_CHANGED, Role, TOP, slice_eq_poll, slice_eq_with_poll,
    tick_changed,
};
use super::saturate::{Concl, DlGuard, DynamicBudget, Guard, Sink, State, flatten, table_bytes};
use hashbrown::HashTable;
use rustc_hash::{FxBuildHasher, FxHashMap, FxHashSet, FxHasher};
use std::hash::{BuildHasher, Hash, Hasher};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU8, AtomicUsize, Ordering};

mod counting_rules;
#[cfg(test)]
mod virtual_univ_tests;
use counting_rules::CountingRules;
pub(super) use counting_rules::RuleRows;
#[cfg(test)]
pub(super) use counting_rules::{ROOTED_DISPATCH_ROWS, scan_only};

/// A clause of the axioms with two or more disjuncts: its body, where an empty one is
/// `owl:Thing`, and its head.
pub type AxClause = (Box<[Ex]>, Box<[Ex]>);

struct ChangedPoll<'a, P> {
    ticks: usize,
    poll: &'a P,
}

impl<E, P: Fn() -> Result<(), E>> ChangedPoll<'_, P> {
    #[inline]
    fn tick(&mut self, work: usize) -> Result<(), E> {
        self.ticks += work;
        if self.ticks >= POLL_CHANGED {
            self.ticks = 0;
            (self.poll)()?;
        }
        Ok(())
    }

    fn eq(&mut self, a: &[Ex], b: &[Ex]) -> Result<bool, E> {
        slice_eq_with_poll(a, b, &mut self.ticks, self.poll)
    }
}

/// Sorts and deduplicates a head in place. For wide heads, heapsort bounds both
/// the work between polls and the scratch allocation.
fn canonicalize_head<E>(
    head: &mut Vec<Ex>,
    work: &mut ChangedPoll<'_, impl Fn() -> Result<(), E>>,
) -> Result<(), E> {
    if head.len() <= 64 {
        head.sort_unstable();
        let len = head.len();
        head.dedup();
        return work.tick(len);
    }

    fn sift_down<E>(
        head: &mut [Ex],
        mut root: usize,
        work: &mut ChangedPoll<'_, impl Fn() -> Result<(), E>>,
    ) -> Result<(), E> {
        while root < head.len() / 2 {
            work.tick(1)?;
            let left = 2 * root + 1;
            let right = left + 1;
            let child = if right < head.len() && head[right] > head[left] {
                right
            } else {
                left
            };
            if head[root] >= head[child] {
                break;
            }
            head.swap(root, child);
            root = child;
        }
        Ok(())
    }

    for root in (0..head.len() / 2).rev() {
        sift_down(head, root, work)?;
    }
    for end in (1..head.len()).rev() {
        work.tick(1)?;
        head.swap(0, end);
        sift_down(&mut head[..end], 0, work)?;
    }
    let mut unique = 1;
    for i in 1..head.len() {
        work.tick(1)?;
        if head[i] != head[unique - 1] {
            head[unique] = head[i];
            unique += 1;
        }
    }
    head.truncate(unique);
    Ok(())
}

struct ClauseKey<'a> {
    fingerprint: u64,
    body: &'a [Ex],
    head: Vec<Ex>,
}

impl<'a> ClauseKey<'a> {
    fn new<E>(
        body: &'a [Ex],
        head: &[Ex],
        work: &mut ChangedPoll<'_, impl Fn() -> Result<(), E>>,
    ) -> Result<Self, E> {
        let mut canonical = Vec::with_capacity(head.len());
        for chunk in head.chunks(POLL_CHANGED) {
            canonical.extend_from_slice(chunk);
            work.tick(chunk.len())?;
        }
        canonicalize_head(&mut canonical, work)?;

        let mut hasher = FxHasher::default();
        for atoms in [body, &canonical] {
            atoms.len().hash(&mut hasher);
            for chunk in atoms.chunks(POLL_CHANGED) {
                chunk.hash(&mut hasher);
                work.tick(chunk.len())?;
            }
        }
        Ok(Self {
            fingerprint: hasher.finish(),
            body,
            head: canonical,
        })
    }

    fn in_table<E>(
        &self,
        keys: &HashTable<ClauseKey<'_>>,
        work: &mut ChangedPoll<'_, impl Fn() -> Result<(), E>>,
    ) -> Result<bool, E> {
        let mut stopped = None;
        let found = keys.find(self.fingerprint, |candidate| {
            let equal = (|| {
                work.tick(1)?;
                Ok(self.fingerprint == candidate.fingerprint
                    && work.eq(self.body, candidate.body)?
                    && work.eq(&self.head, &candidate.head)?)
            })();
            match equal {
                Ok(equal) => equal,
                Err(err) => {
                    stopped = Some(err);
                    true // End the lookup so the caller gets the exact stop error.
                }
            }
        });
        stopped.map_or_else(|| Ok(found.is_some()), Err)
    }
}

/// Indexed item 728 / item 896 (R4) lazy cardinality clause:
/// `(guard, bound, qualified_role, head)`.
type LazyIx = (Option<Ex>, u32, Role, Box<[Ex]>);

/// What Tier D reads in the index.
#[derive(Default)]
pub struct DlIx {
    pub(super) theory: Option<std::sync::Arc<super::dl_data::Theory>>,
    /// the clauses with two or more disjuncts, by id: the body, where an empty one is
    /// `owl:Thing`, and the head
    pub clauses: Vec<AxClause>,
    /// for each body atom, the clauses whose body has it
    pub by_body: FxHashMap<Ex, Vec<u32>>,
    /// the guarded dispatch that the run takes, as the bits of [`super::dl_absorb`]
    pub(super) absorb: u8,
    /// for the atoms with many guarded rows, their postings of `by_body` grouped by the
    /// row's other atom ([`super::dl_absorb::GuardIx`]), which a dispatch reads in place
    /// of the posting and every other reader ignores
    guards: Option<Box<super::dl_absorb::GuardIx>>,
    /// the disjointness sets, by the index's numbering
    pub sets: Vec<Vec<Ex>>,
    /// the hypothetical successor of each existential restriction, and back
    pub hyp: FxHashMap<Ex, Ex>,
    pub of_hyp: FxHashMap<Ex, Ex>,
    /// the core of each existential restriction's successor: its filler and the role's
    /// range, as the sorted expressions that are not intersections
    cores: FxHashMap<Ex, Box<[Ex]>>,
    /// for each successor context, the existential restrictions whose successor it is
    by_succ: FxHashMap<Ex, Vec<Ex>>,
    /// for each role, whether the role of an existential restriction is below it, so that
    /// a universal on it can meet a successor
    reach: Vec<bool>,
    /// for each role, the existential restrictions whose role is below it, by id
    below: Vec<Vec<Ex>>,
    /// One bit per expression that can produce a row in `alls`. Unindexed ids
    /// are kept by the lookup, including the padding bits in the last word.
    has_universal: Box<[u64]>,
    /// Shared reverse directory of (role, holder, filler) transitions for rooted joins.
    pub(super) universal_rows: Vec<(Role, Ex, Ex)>,
    /// whether the run takes a number restriction, so that successor terms can be equal
    pub counting: bool,
    /// whether the index has a self restriction `∃r.Self` in any position, whose atoms and
    /// diagonal roles Eq with `x ≈ u` rewrites in every context (items 1285 and 1521)
    pub self_loops: bool,
    /// the first qualified role; qualified role k is `base + 2k`, its inverse `base + 2k + 1`
    pub(super) base: Role,
    /// the role and the filler of each qualified role `S_B`
    pub(super) quals: Vec<(Role, Ex)>,
    /// for each filler B, the qualified roles `S_B`
    pub(super) quals_of: FxHashMap<Ex, Vec<Role>>,
    /// the at-most restrictions: for each holder, the bound and the role it counts by
    atmost: FxHashMap<Ex, (u32, Role)>,
    /// the holders, bounds and roles of the at-most restrictions
    pub(super) atmosts: Vec<(Ex, u32, Role)>,
    /// item 728 / item 896 (R4) clauses of a cardinality in a negative position: the
    /// optional guard expression over x, the bound the at-most rule counts to, the
    /// qualified role and the head's atoms over x
    pub(super) lazy: Vec<LazyIx>,
    /// guarded lazy clause ids indexed by their guard expression over x
    lazy_by_guard: FxHashMap<Ex, Vec<u32>>,
    counting_rules: Option<Box<CountingRules>>,
    /// factored object-role disjointness index (closed under inverses)
    pub(super) rdis: super::index::RoleDisjointIndex,
    /// By role, whether it is simple and below a declared irreflexive role or its inverse.
    pub(super) irreflexive: Vec<bool>,
    /// with counting, for each role and qualified role t, whether a role literal below t
    /// can hold over a successor term: the roles of the existential restrictions, the
    /// qualified roles they give, and their inverses once a predecessor can be counted
    carry: Vec<bool>,
    /// with counting and no root, for each ordinary role `r < base`, whether `r` is isolated
    /// (under subroles, superroles, and inverses) from every counting, qualification,
    /// self-count, and minimum-witness inequality interface so cautious virtual
    /// universal-over-Skolem premises remain sound on `r`; empty when `!counting` or rooted
    virt_univ_safe: Vec<bool>,
    /// whether at least one ordinary role is safe for virtual universal-over-Skolem premises
    /// in a counting unrooted run
    virt_univ_safe_any: bool,
    /// in a rooted run, the context of the root, which has the empty core
    pub root: Option<Ex>,
    /// in a rooted run, each constant with its singleton class `N_u`, by constant
    pub consts: Vec<(u32, Ex)>,
    /// in a rooted run with counting, the existential restrictions of each minimum's
    /// holder, whose successor terms differ
    pub ne_of: FxHashMap<Ex, Vec<Ex>>,
    /// whether the run orders its number restrictions, as [`super::dl_norm::DlAx::order`]
    pub order: bool,
    /// for a minimum's name, the names of the minimums that entail it, as
    /// [`super::dl_norm::DlAx::blockers`]
    pub blockers: FxHashMap<Ex, Box<[Ex]>>,
    /// optional generated weakening targets that non-unit `process()` skips when
    /// `number_order` was not truncated, as [`super::dl_norm::DlAx::skip_weaken`]
    skip_weaken: FxHashMap<Ex, Box<[Ex]>>,
    /// for a minimum's name that has witnesses of its own, their conjunction
    pub witnesses: FxHashMap<Ex, Ex>,
    /// by expression, whether it is a minimum's name, for the order of atoms
    least: Vec<bool>,
    /// item 1450: for each counted role, and the inverse of a qualified one, the unary atom
    /// of the current element as its own neighbour, as [`super::dl_norm::DlAx::self_counts`]
    pub(super) self_of: FxHashMap<Role, Ex>,
    /// item 1450: the counted roles S with a filler B other than ⊤ and the atom of
    /// `S(x, x) ∧ B(x)`, which a ground term gets from its two premises
    pub(super) self_quals: Vec<(Role, Ex, Ex)>,
    /// item 1450: the atoms of [`DlIx::self_of`], sorted, so that a rule tests an atom
    /// with a binary search
    pub(super) self_atoms: Vec<Ex>,
    /// item 1450: the rows that count by a self-count atom, as the atom and the row's
    /// position, at-most restrictions first and then lazy clauses, sorted by atom
    self_rows: Vec<(Ex, u32)>,
    /// item 1284: in a rooted run, pure universal expressions (`Forall` or automaton `Fresh`)
    /// reachable from `TOP` via `told_of` whose only active rules are universal propagations.
    /// Omitted from per-constant `init` seeding and `hyper_at` `told_of` expansion; their
    /// `(role, filler)` propagations are carried in [`DlIx::top_alls`], sorted by id.
    pub(super) top_pure_univ: Vec<Ex>,
    /// item 1284: in a rooted run, the non-pure-universal targets reached from `TOP` directly
    /// or through [`DlIx::top_pure_univ`] that `init` emits per constant, sorted by id.
    pub(super) top_emit: Vec<Ex>,
    /// item 1284: in a rooted run, the `(role, filler)` universal propagations contributed by
    /// [`DlIx::top_pure_univ`] (deduplicated and excluding those already on `TOP`), fired by
    /// `on_role` whenever a constant has a matching role atom.
    pub(super) top_alls: Vec<(Role, Ex)>,
    /// in a rooted run with counting and at-most restrictions, the numbering of the
    /// auxiliary constants that the Nom rule introduces (roadmap item 1283)
    pub(super) nom: Option<Box<NomIx>>,
    /// Algebraic cardinality index for QCR clash detection and forced entailment (item 603).
    pub(super) card: Option<Box<super::dl_card::CardIx>>,
}

/// The default bound Λ on the depth of the auxiliary constants of the Nom rule.
const NOM_DEPTH: u32 = 4;
/// The maximum depth Λ accepted by the auxiliary constant index.
pub(super) const NOM_DEPTH_MAX: u32 = 32;
/// The constants of a rooted run stay below this bound, so that every id fits a `u32`
/// with room to spare.
const NOM_IDS: u64 = 1 << 30;

pub(super) fn nom_depth() -> u32 {
    #[cfg(test)]
    if let Some(depth) = NOM_DEPTH_TEST.with(|depth| depth.get()) {
        return depth.min(NOM_DEPTH_MAX);
    }
    NOM_DEPTH
}

#[cfg(test)]
thread_local! {
    pub(super) static NOM_DEPTH_TEST: std::cell::Cell<Option<u32>> =
        const { std::cell::Cell::new(None) };
}

/// The auxiliary constants `o_{ρ·S·i}` of the journal's Nom rule. A constant's nominal
/// label `ρ` is a word over the letters `(S, i)` of the at-most restrictions, one for
/// each qualified role `S` and each `i` up to the largest bound over `S`. The ids number
/// the constants of each depth after those of every shallower depth, so that a deeper
/// constant is greater in the order of constants, as Definition 7 asks. The numbering is
/// a function of the parent, the role and `i` alone, so that every context names one
/// constant with one id and the run allocates nothing for it.
#[derive(Default, Debug)]
pub(super) struct NomIx {
    /// the first id of each depth, and after the last the end of the deepest
    bases: Vec<u32>,
    /// the qualified roles of the at-most restrictions, ascending, with the offset of
    /// their first letter and their largest bound
    letters: Vec<(Role, u32, u32)>,
    /// the number of letters
    width: u32,
}

/// In-place, zero-allocation sort that polls `tick` on every element step so that large
/// inputs observe cancellation or deadlines without waiting for the entire sort. A poll
/// that stops it leaves the elements permuted and none lost. A slice that is already in
/// order returns after one pass. Otherwise the sort partitions three ways around a median
/// of three that it first moves to the front of the range, which takes a run of equal
/// elements out in one pass, and sorts short ranges by insertion. The three candidates
/// come from a fixed pseudo-random sequence of positions, so the runs of an input that is
/// nearly in order, such as the names of a file's assertions in the order the file states
/// them, split as evenly as a shuffled input does, and the same input always sorts by the
/// same steps. A range more than twice as many partitions deep as the slice has binary
/// digits goes to the heapsort of [`sort_polled_by`], so the worst case stays
/// `O(n log n)`. Equal elements of a total order are interchangeable, so the result is
/// the one the heapsort gives, in far fewer comparisons and moves of the long lists of
/// axioms and names that the bounds sort.
pub(super) fn sort_polled<T: Ord, E>(
    slice: &mut [T],
    tick: &mut impl FnMut(usize) -> Result<(), E>,
) -> Result<(), E> {
    /// the longest range that insertion sorts
    const SHORT: usize = 16;
    let mut ordered = 1;
    while ordered < slice.len() && slice[ordered - 1] <= slice[ordered] {
        tick(1)?;
        ordered += 1;
    }
    if ordered >= slice.len() {
        return Ok(());
    }
    // The ranges left to sort, each with the partitions above it. The smaller side of a
    // partition is sorted first, so a pushed range is at least as long as the one in
    // hand, and the stack holds at most one range for each halving of the slice.
    let mut stack = [(0usize, 0usize, 0usize); usize::BITS as usize];
    let mut top = 0;
    let (mut lo, mut hi, mut depth) = (0, slice.len(), 0);
    // the partitions above a range before the heapsort takes it
    let deepest = 2 * (usize::BITS - slice.len().leading_zeros()) as usize;
    // the state of the xorshift sequence that places the pivot candidates
    let mut seed = 0x9E37_79B9_7F4A_7C15_u64;
    loop {
        if hi - lo <= SHORT {
            for i in lo + 1..hi {
                tick(1)?;
                let mut j = i;
                while j > lo && slice[j - 1] > slice[j] {
                    tick(1)?;
                    slice.swap(j - 1, j);
                    j -= 1;
                }
            }
        } else if depth > deepest {
            sort_polled_by(&mut slice[lo..hi], T::lt, tick)?;
        } else {
            let mut place = || {
                seed ^= seed << 13;
                seed ^= seed >> 7;
                seed ^= seed << 17;
                lo + (seed % (hi - lo) as u64) as usize
            };
            let (first, second, third) = (place(), place(), place());
            let (a, b, c) = (&slice[first], &slice[second], &slice[third]);
            let median = if (a <= b) == (b <= c) {
                second
            } else if (b <= a) == (a <= c) {
                first
            } else {
                third
            };
            slice.swap(lo, median);
            // `[lo, lt)` is below the pivot, `[lt, i)` equals it, with the pivot itself at
            // `lt`, and `[gt, hi)` is above
            let (mut lt, mut i, mut gt) = (lo, lo + 1, hi);
            while i < gt {
                tick(1)?;
                match slice[i].cmp(&slice[lt]) {
                    std::cmp::Ordering::Less => {
                        slice.swap(lt, i);
                        lt += 1;
                        i += 1;
                    }
                    std::cmp::Ordering::Greater => {
                        gt -= 1;
                        slice.swap(i, gt);
                    }
                    std::cmp::Ordering::Equal => i += 1,
                }
            }
            let (small, large) = if lt - lo <= hi - gt {
                ((lo, lt), (gt, hi))
            } else {
                ((gt, hi), (lo, lt))
            };
            depth += 1;
            if large.1 - large.0 > 1 {
                stack[top] = (large.0, large.1, depth);
                top += 1;
            }
            if small.1 - small.0 > 1 {
                (lo, hi) = small;
                continue;
            }
        }
        if top == 0 {
            return Ok(());
        }
        top -= 1;
        (lo, hi, depth) = stack[top];
    }
}

/// In-place, zero-allocation heapsort that polls `tick` on every sift step. It makes no
/// assumption about `less` beyond a strict weak order, and it is the fallback of the
/// partitioning sorts.
pub(super) fn sort_polled_by<T, E>(
    slice: &mut [T],
    less: impl Fn(&T, &T) -> bool,
    tick: &mut impl FnMut(usize) -> Result<(), E>,
) -> Result<(), E> {
    let n = slice.len();
    if n <= 1 {
        return Ok(());
    }
    let sift_down = |slice: &mut [T],
                     mut root: usize,
                     end: usize,
                     tick: &mut dyn FnMut(usize) -> Result<(), E>|
     -> Result<(), E> {
        loop {
            tick(1)?;
            let left = 2 * root + 1;
            if left >= end {
                break;
            }
            let mut swap = root;
            if less(&slice[swap], &slice[left]) {
                swap = left;
            }
            let right = left + 1;
            if right < end && less(&slice[swap], &slice[right]) {
                swap = right;
            }
            if swap == root {
                break;
            }
            slice.swap(root, swap);
            root = swap;
        }
        Ok(())
    };
    let mut start = n / 2;
    while start > 0 {
        start -= 1;
        sift_down(slice, start, n, tick)?;
    }
    let mut end = n;
    while end > 1 {
        end -= 1;
        slice.swap(0, end);
        sift_down(slice, 0, end, tick)?;
    }
    Ok(())
}

/// In-place, zero-allocation sort of small copyable keys for the lists a rule sorts on
/// every application. It polls `tick` on every element step, as [`sort_polled`] does on
/// every sift step, so a long list still observes cancellation and deadlines, and a
/// poll that stops it leaves the keys permuted and none lost. The sort
/// partitions around a median of three, using a three-way split for repeated samples
/// to remove equal keys in one pass. Short ranges use insertion sort. A range that keeps partitioning
/// unevenly goes to the heapsort, so the worst case stays `O(n log n)`.
pub(super) fn sort_polled_keys<T: Ord + Copy, E>(
    slice: &mut [T],
    tick: &mut impl FnMut(usize) -> Result<(), E>,
) -> Result<(), E> {
    /// the longest range that insertion sorts
    const SHORT: usize = 16;
    // The ranges left to sort. The smaller side of a partition is sorted first, so a
    // pushed range is at least as long as the one in hand, and the stack holds at most
    // one range for each halving of the slice.
    let mut stack = [(0usize, 0usize); usize::BITS as usize];
    let mut top = 0;
    let (mut lo, mut hi) = (0, slice.len());
    // the uneven partitions the sort accepts before the heapsort takes a range
    let mut uneven = 2 * (usize::BITS - slice.len().leading_zeros()) as usize;
    loop {
        if hi - lo <= SHORT {
            // by swaps, so that a poll that stops the sort leaves every key in the slice
            for i in lo + 1..hi {
                tick(1)?;
                let mut j = i;
                while j > lo && slice[j - 1] > slice[j] {
                    tick(1)?;
                    slice.swap(j - 1, j);
                    j -= 1;
                }
            }
        } else {
            let mid = lo + (hi - lo) / 2;
            let last = hi - 1;
            let (a, b, c) = (slice[lo], slice[mid], slice[last]);
            let pivot = a.max(b).min(a.min(b).max(c));
            let (lt, gt) = if a != b && b != c && a != c {
                // For mostly distinct keys, swap unconditionally. On a miss
                // both keys are at least the pivot, so only hits advance lt.
                slice.swap(
                    if pivot == b {
                        mid
                    } else if pivot == a {
                        lo
                    } else {
                        last
                    },
                    last,
                );
                let mut lt = lo;
                for i in lo..last {
                    tick(1)?;
                    let small = slice[i] < pivot;
                    slice.swap(lt, i);
                    lt += usize::from(small);
                }
                slice.swap(lt, last);
                (lt, lt + 1)
            } else {
                // `[lo, lt)` is below the pivot, `[lt, i)` equals it and `[gt, hi)` is above
                let (mut lt, mut i, mut gt) = (lo, lo, hi);
                while i < gt {
                    tick(1)?;
                    match slice[i].cmp(&pivot) {
                        std::cmp::Ordering::Less => {
                            slice.swap(lt, i);
                            lt += 1;
                            i += 1;
                        }
                        std::cmp::Ordering::Greater => {
                            gt -= 1;
                            slice.swap(i, gt);
                        }
                        std::cmp::Ordering::Equal => i += 1,
                    }
                }
                (lt, gt)
            };
            let (small, mut large) = if lt - lo <= hi - gt {
                ((lo, lt), (gt, hi))
            } else {
                ((gt, hi), (lo, lt))
            };
            if small.1 - small.0 < (hi - lo) / 8 {
                if uneven == 0 {
                    sort_polled_by(&mut slice[large.0..large.1], T::lt, tick)?;
                    large = (large.1, large.1);
                } else {
                    uneven -= 1;
                }
            }
            if large.1 - large.0 > 1 {
                stack[top] = large;
                top += 1;
            }
            if small.1 - small.0 > 1 {
                (lo, hi) = small;
                continue;
            }
        }
        if top == 0 {
            return Ok(());
        }
        top -= 1;
        (lo, hi) = stack[top];
    }
}

impl NomIx {
    /// Constructs a `NomIx` from `(role, bound)` pairs, enforcing [`NOM_DEPTH_MAX`],
    /// pre-admitting temporary and retained buffers through `admit` before allocating, and
    /// polling cancellation through `tick`.
    pub(super) fn build<E>(
        consts: u32,
        bounds: impl IntoIterator<Item = (Role, u32)> + Clone,
        cap: u32,
        admit: &mut impl FnMut(usize) -> Result<(), E>,
        tick: &mut impl FnMut(usize) -> Result<(), E>,
        overflow: impl Fn() -> E,
    ) -> Result<NomIx, E> {
        let cap = cap.min(NOM_DEPTH_MAX);
        let mut eligible = 0usize;
        for (_, n) in bounds.clone() {
            tick(1)?;
            if n > 0 && n as usize <= AT_MOST_WIDEST {
                eligible = eligible.checked_add(1).ok_or_else(&overflow)?;
            }
        }
        let by_role_bytes = eligible
            .checked_mul(std::mem::size_of::<(Role, u32)>())
            .ok_or_else(&overflow)?;
        let letters_max_bytes = eligible
            .checked_mul(std::mem::size_of::<(Role, u32, u32)>())
            .ok_or_else(&overflow)?;
        let bases_max_bytes = (cap as usize)
            .checked_add(2)
            .and_then(|n| n.checked_mul(std::mem::size_of::<u32>()))
            .ok_or_else(&overflow)?;
        let peak_bytes = std::mem::size_of::<NomIx>()
            .checked_add(by_role_bytes)
            .and_then(|b| b.checked_add(letters_max_bytes))
            .and_then(|b| b.checked_add(bases_max_bytes))
            .ok_or_else(&overflow)?;
        admit(peak_bytes)?;

        let mut by_role: Vec<(Role, u32)> = Vec::with_capacity(eligible);
        for (q, n) in bounds {
            tick(1)?;
            if n > 0 && n as usize <= AT_MOST_WIDEST {
                by_role.push((q, n));
            }
        }
        sort_polled(&mut by_role, tick)?;
        // Deduplicate roles in place, retaining the largest bound per qualified role.
        let mut distinct = 0usize;
        for i in 0..by_role.len() {
            tick(1)?;
            let (q, n) = by_role[i];
            if distinct > 0 && by_role[distinct - 1].0 == q {
                by_role[distinct - 1].1 = by_role[distinct - 1].1.max(n);
            } else {
                by_role[distinct] = (q, n);
                distinct += 1;
            }
        }
        by_role.truncate(distinct);

        let mut width = 0u64;
        let mut valid = true;
        for &(_, n) in &by_role {
            tick(1)?;
            let Some(next) = width.checked_add(u64::from(n)).filter(|&w| w <= NOM_IDS) else {
                width = 0;
                valid = false;
                break;
            };
            width = next;
        }
        let mut letters: Vec<(Role, u32, u32)> = if valid {
            Vec::with_capacity(by_role.len())
        } else {
            Vec::new()
        };
        if valid {
            let mut off = 0u32;
            for &(q, n) in &by_role {
                tick(1)?;
                letters.push((q, off, n));
                off += n;
            }
        }
        drop(by_role);

        let width = width as u32;
        let mut bases_len = 1usize;
        let (mut at, mut count) = (0u64, u64::from(consts));
        for _ in 0..=cap {
            tick(1)?;
            let Some(end) = at.checked_add(count).filter(|&e| e <= NOM_IDS) else {
                break;
            };
            bases_len += 1;
            at = end;
            let Some(next) = count.checked_mul(u64::from(width)) else {
                break;
            };
            if next == 0 {
                break;
            }
            count = next;
        }
        let mut bases = Vec::with_capacity(bases_len);
        bases.push(0u32);
        let (mut at, mut count) = (0u64, u64::from(consts));
        for _ in 0..=cap {
            tick(1)?;
            let Some(end) = at.checked_add(count).filter(|&e| e <= NOM_IDS) else {
                break;
            };
            bases.push(end as u32);
            at = end;
            let Some(next) = count.checked_mul(u64::from(width)) else {
                break;
            };
            if next == 0 {
                break;
            }
            count = next;
        }
        debug_assert_eq!(bases.len(), bases_len);
        Ok(NomIx {
            bases,
            letters,
            width,
        })
    }

    #[cfg(test)]
    fn new(consts: u32, bounds: &[(Role, u32)], cap: u32) -> NomIx {
        NomIx::build::<std::convert::Infallible>(
            consts,
            bounds.iter().copied(),
            cap,
            &mut |_| Ok(()),
            &mut |_| Ok(()),
            || unreachable!("test bounds overflow"),
        )
        .unwrap()
    }

    /// The depth Λ: constants of this depth are not parents.
    #[cfg(test)]
    pub(super) fn limit(&self) -> u32 {
        self.bases.len().saturating_sub(2) as u32
    }

    /// The first auxiliary constant: every constant below it is an original one.
    pub(super) fn first(&self) -> u32 {
        self.bases.get(1).copied().unwrap_or(u32::MAX)
    }

    /// The depth of constant u, the length of its nominal label.
    pub(super) fn depth(&self, u: u32) -> u32 {
        self.bases.partition_point(|&b| b <= u).saturating_sub(1) as u32
    }

    /// The offset of the letters of qualified role q and its largest bound, if any.
    fn offset(&self, q: Role) -> Option<(u32, u32)> {
        let i = self.letters.binary_search_by_key(&q, |&(r, ..)| r).ok()?;
        Some((self.letters[i].1, self.letters[i].2))
    }

    /// The constant `u_{ρ·q·i}` for i from 1, or none at the depth bound.
    pub(super) fn child(&self, u: u32, q: Role, i: u32) -> Option<u32> {
        let d = self.depth(u) as usize;
        if d + 2 >= self.bases.len() || i == 0 {
            return None;
        }
        let (off, most) = self.offset(q)?;
        if i > most {
            return None;
        }
        let at = u64::from(u - self.bases[d])
            .checked_mul(u64::from(self.width))?
            .checked_add(u64::from(off) + u64::from(i - 1))?;
        let id = u64::from(self.bases[d + 1]).checked_add(at)?;
        (id < u64::from(self.bases[d + 2])).then_some(id as u32)
    }

    pub(super) fn bytes(&self) -> usize {
        std::mem::size_of::<NomIx>() + self.bases.capacity() * 4 + self.letters.capacity() * 12
    }
}

impl DlIx {
    /// The restrictions whose successor is each context, for tests in other modules.
    #[cfg(test)]
    pub(super) fn by_succ_mut(&mut self) -> &mut FxHashMap<Ex, Vec<Ex>> {
        &mut self.by_succ
    }

    pub fn new(dl: &super::dl_norm::DlAx, sets: &[Vec<Ex>], ix: &Index, nodes: usize) -> DlIx {
        let mut d = DlIx {
            sets: sets.to_vec(),
            hyp: dl.hyp.clone(),
            of_hyp: dl.hyp.iter().map(|(&e, &h)| (h, e)).collect(),
            counting: dl.counting,
            root: dl.root,
            ne_of: dl.ne.iter().cloned().collect(),
            absorb: dl.absorb,
            ..DlIx::default()
        };
        for (b, h) in &dl.clauses {
            let id = d.clauses.len() as u32;
            let mut b = b.clone();
            if b.is_empty() {
                b.push(TOP);
            }
            b.sort_unstable();
            b.dedup();
            for &a in &b {
                d.by_body.entry(a).or_default().push(id);
            }
            d.clauses
                .push((b.into_boxed_slice(), h.clone().into_boxed_slice()));
        }
        if let Some(t) = &dl.theory {
            // Only datatype premises have this final posting, immediately past the
            // static clause table. Ordinary dispatch already bounds-checks each id.
            let theory_id = u32::try_from(d.clauses.len()).expect("Tier D clause id");
            for e in t.premises() {
                d.by_body.entry(e).or_default().push(theory_id);
            }
        }
        let mut roles: Vec<Role> = Vec::new();
        let n = ix.roles.sup.len();
        d.below = vec![Vec::new(); n];
        // the roles whose successors a rule asks for: the universals' and the propagations'
        // (`alls`), and with counting
        // the at-most restrictions' and the inverses of the qualified roles'; only these
        // get lists, so that a role with many superroles costs nothing for the others
        let mut wanted = vec![false; n];
        let mut ps = Vec::new();
        d.has_universal = vec![!0; nodes.div_ceil(64)].into_boxed_slice();
        for e in 0..nodes as Ex {
            alls(ix, e, &mut ps);
            if ps.is_empty() {
                d.has_universal[e as usize / 64] &= !(1 << (e % 64));
            }
            for &(r, _) in &ps {
                if let Some(w) = wanted.get_mut(r as usize) {
                    *w = true;
                }
            }
        }
        for (s, b) in dl
            .atmost
            .iter()
            .map(|&(_, _, s, b)| (s, b))
            .chain(dl.lazy.iter().map(|&(_, _, s, b, _)| (s, b)))
        {
            let r = if b == TOP { Some(s) } else { ix.roles.inv(s) };
            if let Some(w) = r.and_then(|r| wanted.get_mut(r as usize)) {
                *w = true;
            }
        }
        for e in 0..nodes as Ex {
            let h = ix.head(e);
            if matches!(h.node, Node::SelfLoop(_)) {
                d.self_loops = true;
            }
            if d.root.is_some()
                && let Node::Nominal(k) = h.node
            {
                d.consts.push((k, e));
            }
            if let Node::Exist(r, _) = h.node {
                let mut core = Vec::new();
                flatten(ix, h.succ, &mut core);
                d.cores.insert(e, core.into_boxed_slice());
                let es = d.by_succ.entry(h.succ).or_default();
                // the scans of `reaching` merge these lists in ascending order
                debug_assert!(es.last().is_none_or(|&l| l < e));
                es.push(e);
                roles.push(r);
                for &s in ix
                    .roles
                    .sup
                    .get(r as usize)
                    .map_or(&[][..], |v| v.as_slice())
                {
                    if wanted.get(s as usize) == Some(&true)
                        && let Some(b) = d.below.get_mut(s as usize)
                    {
                        b.push(e);
                    }
                }
                if wanted.get(r as usize) == Some(&true)
                    && let Some(b) = d.below.get_mut(r as usize)
                    && b.last() != Some(&e)
                {
                    b.push(e);
                }
            }
        }
        roles.sort_unstable();
        roles.dedup();
        d.reach = vec![false; n];
        for &r in &roles {
            for &s in ix
                .roles
                .sup
                .get(r as usize)
                .map_or(&[][..], |v| v.as_slice())
            {
                if let Some(x) = d.reach.get_mut(s as usize) {
                    *x = true;
                }
            }
            if let Some(x) = d.reach.get_mut(r as usize) {
                *x = true;
            }
        }
        // the qualified roles above the index's, an even number so that a role's inverse
        // flips its last bit
        d.base = (n as Role + 1) & !1;
        let mut qual: FxHashMap<(Role, Ex), Role> = FxHashMap::default();
        let mut qualified = |d: &mut DlIx, s: Role, b: Ex| {
            if b == TOP {
                s
            } else {
                *qual.entry((s, b)).or_insert_with(|| {
                    let q = d.base + 2 * d.quals.len() as Role;
                    d.quals.push((s, b));
                    d.quals_of.entry(b).or_default().push(q);
                    q
                })
            }
        };
        let self_counts: FxHashMap<(Role, Ex), Ex> = dl
            .self_counts
            .iter()
            .map(|&(s, b, a)| ((s, b), a))
            .collect();
        let selfs = |d: &mut DlIx, s: Role, b: Ex, q: Role| {
            if let Some(&a) = self_counts.get(&(s, b)) {
                d.self_of.insert(q, a);
                if q >= d.base {
                    d.self_of.insert(q ^ 1, a);
                }
            }
        };
        for &(m, k, s, b) in &dl.atmost {
            let q = qualified(&mut d, s, b);
            selfs(&mut d, s, b, q);
            d.atmost.insert(m, (k, q));
            d.atmosts.push((m, k, q));
        }
        for (guard, k, s, b, head) in &dl.lazy {
            let q = qualified(&mut d, *s, *b);
            selfs(&mut d, *s, *b, q);
            let id = d.lazy.len() as u32;
            if let Some(g) = *guard {
                d.lazy_by_guard.entry(g).or_default().push(id);
            }
            d.lazy
                .push((*guard, *k, q, head.clone().into_boxed_slice()));
        }
        d.self_quals = dl
            .self_counts
            .iter()
            .filter(|&&(_, b, _)| b != TOP)
            .copied()
            .collect();
        d.self_atoms = d.self_of.values().copied().collect();
        d.self_atoms.sort_unstable();
        d.self_atoms.dedup();
        let lazy_start = d.atmosts.len() as u32;
        let mut rows: Vec<(Ex, u32)> = Vec::new();
        for (i, &(_, _, q)) in d.atmosts.iter().enumerate() {
            if let Some(&a) = d.self_of.get(&q) {
                rows.push((a, i as u32));
            }
        }
        for (j, &(_, _, q, _)) in d.lazy.iter().enumerate() {
            if let Some(&a) = d.self_of.get(&q) {
                rows.push((a, lazy_start + j as u32));
            }
        }
        rows.sort_unstable();
        d.self_rows = rows;
        // `d.nom` is built in `Index::build` so its buffers are admitted and polled against
        // the caller's memory and cancellation bounds.
        d.order = dl.order;
        d.blockers = dl
            .blockers
            .iter()
            .map(|(&h, v)| (h, v.clone().into_boxed_slice()))
            .collect();
        d.skip_weaken = dl
            .skip_weaken
            .iter()
            .map(|(&h, v)| (h, v.clone().into_boxed_slice()))
            .collect();
        d.witnesses = dl
            .least
            .iter()
            .filter_map(|&(g, w)| w.map(|w| (g, w)))
            .collect();
        if d.order {
            d.least = vec![false; nodes];
            for &(g, _) in &dl.least {
                if let Some(x) = d.least.get_mut(g as usize) {
                    *x = true;
                }
            }
        }
        // `d.rdis` and `d.virt_univ_safe` are built in `Index::build` via [`DlIx::build_rdis`]
        // and [`DlIx::build_virt_univ_safe`] so their buffers are pre-admitted and polled
        // against the caller's memory and cancellation bounds.
        if d.counting {
            d.carry = d.carried(ix, &roles);
        }
        d
    }

    /// Populates `self.rdis` from normalized `dl.rdis` under cooperative stop polling (`tick`)
    /// and scoped memory admission (`admit`). Returns the retained capacity bytes of
    /// [`RoleDisjointIndex`].
    pub(super) fn build_rdis(
        &mut self,
        dl: &super::dl_norm::DlAx,
        ix: &Index,
        tick: &mut impl FnMut(usize) -> Result<(), super::index::Halt>,
        admit: &mut impl FnMut(usize, bool) -> Result<(), super::index::Halt>,
        polled_sort: bool,
    ) -> Result<usize, super::index::Halt> {
        if dl.rdis.is_empty() {
            return Ok(0);
        }
        let mut grow = |_: usize| Ok::<(), super::index::Halt>(());
        let mut overflow = || super::index::Halt::Memory(usize::MAX);
        let built = super::index::RoleDisjointIndex::build(
            &dl.rdis,
            &ix.roles.sup,
            &ix.roles.inv,
            admit,
            &mut grow,
            &mut overflow,
            tick,
            polled_sort,
        )?;
        let retained = built.bytes_poll(tick)?;
        self.rdis = built;
        Ok(retained)
    }

    /// Populates `self.card` from normalized `dl.card` under cooperative stop polling (`tick`)
    /// and scoped memory admission (`admit`). Returns the retained capacity bytes of `CardIx`.
    pub(super) fn build_card(
        &mut self,
        dl: &super::dl_norm::DlAx,
        ix: &Index,
        sets: &[Vec<Ex>],
        nodes: usize,
        tick: &mut impl FnMut(usize) -> Result<(), super::index::Halt>,
        admit: &mut impl FnMut(usize, bool) -> Result<(), super::index::Halt>,
    ) -> Result<usize, super::index::Halt> {
        if !self.counting || dl.card.is_empty() {
            return Ok(0);
        }
        tick(1)?;
        // First pass: count exact element totals so every temporary buffer is admitted
        // before allocation.
        let mut n_told = 0usize;
        let mut n_conj = 0usize;
        let mut n_exist = 0usize;
        let mut n_nom = 0usize;
        for e in 0..nodes as Ex {
            tick(1)?;
            let h = ix.head(e);
            match h.node {
                Node::Conj(..) => n_conj += 1,
                Node::Exist(..) => n_exist += 1,
                Node::Nominal(_) => n_nom += 1,
                _ => {}
            }
            n_told += ix.told_of(h).len();
        }
        let scan_bytes = n_told
            .saturating_mul(std::mem::size_of::<(Ex, Ex)>())
            .saturating_add(n_conj.saturating_mul(std::mem::size_of::<(Ex, Ex, Ex)>()))
            .saturating_add(n_exist.saturating_mul(std::mem::size_of::<(Role, Ex)>()))
            .saturating_add(super::dl_card::hash_table_bytes(
                n_nom,
                std::mem::size_of::<Ex>(),
            ));
        if scan_bytes > 0 {
            admit(scan_bytes, true)?;
        }
        let mut told_subs: Vec<(Ex, Ex)> = Vec::with_capacity(n_told);
        let mut conj_operands: Vec<(Ex, Ex, Ex)> = Vec::with_capacity(n_conj);
        let mut exist_nodes: Vec<(Role, Ex)> = Vec::with_capacity(n_exist);
        let mut nominal_exes: FxHashSet<Ex> = FxHashSet::default();
        if n_nom > 0 {
            nominal_exes.reserve(n_nom);
        }
        for e in 0..nodes as Ex {
            tick(1)?;
            let h = ix.head(e);
            match h.node {
                Node::Conj(a, b) => conj_operands.push((e, a, b)),
                Node::Exist(r, f) => exist_nodes.push((r, f)),
                Node::Nominal(_) => {
                    nominal_exes.insert(e);
                }
                _ => {}
            }
            for &t in ix.told_of(h) {
                told_subs.push((e, t));
            }
        }
        let built_res = super::dl_card::CardIx::build_admitted(
            &dl.card,
            &ix.roles.sup,
            &self.rdis,
            &ix.roles.range,
            &told_subs,
            sets,
            &dl.clauses,
            &conj_operands,
            &exist_nodes,
            &nominal_exes,
            u64::from(super::dl_norm::MAX_MIN),
            tick,
            admit,
        );
        drop(told_subs);
        drop(conj_operands);
        drop(exist_nodes);
        drop(nominal_exes);
        if scan_bytes > 0 {
            admit(scan_bytes, false)?;
        }
        let (built, retained) = built_res?;
        if !built.is_empty() {
            self.card = Some(Box::new(built));
            Ok(retained)
        } else {
            Ok(0)
        }
    }

    /// Whether the run takes a guarded dispatch and some atom has enough guarded rows for
    /// a directory. A run that answers false admits and builds nothing.
    pub(super) fn wants_guards(
        &self,
        tick: &mut impl FnMut(usize) -> Result<(), super::index::Halt>,
    ) -> Result<bool, super::index::Halt> {
        use super::dl_absorb::{FORCE, GROUND, GuardIx, LOCAL};
        if self.absorb & (LOCAL | GROUND) == 0 {
            return Ok(false);
        }
        GuardIx::wanted(&self.clauses, &self.by_body, self.absorb & FORCE != 0, tick)
    }

    /// Builds the directory of guarded rows ([`super::dl_absorb::GuardIx`]) when the run
    /// takes a guarded dispatch and some atom has enough guarded rows. The directory's
    /// boxed header, its lists and its scratch are admitted before they are allocated,
    /// and the answer is the bytes retained, zero without a directory. A refused
    /// admission leaves the index without a directory, which the caller may take as the
    /// plain postings.
    pub(super) fn build_guards(
        &mut self,
        tick: &mut impl FnMut(usize) -> Result<(), super::index::Halt>,
        admit: &mut impl FnMut(usize, bool) -> Result<(), super::index::Halt>,
    ) -> Result<usize, super::index::Halt> {
        use super::dl_absorb::{FORCE, GROUND, GuardIx, LOCAL};
        if self.absorb & (LOCAL | GROUND) == 0 {
            return Ok(0);
        }
        let force = self.absorb & FORCE != 0;
        let built = GuardIx::build(&self.clauses, &self.by_body, force, tick, admit)?;
        let bytes = built.as_deref().map_or(0, GuardIx::bytes);
        self.guards = built;
        Ok(bytes)
    }

    /// The entries that [`DlIx::guard_view`] reads at most for the dispatch that `bit`
    /// names, zero when the run does not take that dispatch or keeps no directory.
    #[inline]
    pub(super) fn guard_probes(&self, bit: u8) -> usize {
        if self.absorb & bit == 0 {
            return 0;
        }
        self.guards
            .as_deref()
            .map_or(0, super::dl_absorb::GuardIx::probes)
    }

    /// Whether the index holds a directory of guarded rows.
    pub(super) fn has_guards(&self) -> bool {
        self.guards.is_some()
    }

    /// The directory of atom `d` for the dispatch that `bit` of [`super::dl_absorb`]
    /// names, when the run takes that dispatch and the atom has a directory.
    #[inline]
    pub(super) fn guard_view(&self, bit: u8, d: Ex) -> Option<super::dl_absorb::View<'_>> {
        if self.absorb & bit == 0 {
            return None;
        }
        self.guards.as_deref()?.of(d)
    }

    /// Build one shared reverse directory for role arrivals. The two passes reserve
    /// the full directory before allocation and retain every inverse-existential row.
    pub(super) fn build_universal_rows(
        &mut self,
        ix: &Index,
        nodes: usize,
        tick: &mut impl FnMut(usize) -> Result<(), super::index::Halt>,
        admit: &mut impl FnMut(usize, bool) -> Result<(), super::index::Halt>,
    ) -> Result<usize, super::index::Halt> {
        let mut count = 0usize;
        for d in 0..nodes as Ex {
            tick(1)?;
            for _ in universal_rows(ix, d) {
                tick(1)?;
                count = count
                    .checked_add(1)
                    .ok_or(super::index::Halt::Memory(usize::MAX))?;
            }
        }
        let bytes = count
            .checked_mul(size_of::<(Role, Ex, Ex)>())
            .ok_or(super::index::Halt::Memory(usize::MAX))?;
        admit(bytes, true)?;
        let mut rows = Vec::with_capacity(count);
        for d in 0..nodes as Ex {
            tick(1)?;
            for (r, b) in universal_rows(ix, d) {
                tick(1)?;
                rows.push((r, d, b));
            }
        }
        sort_polled(&mut rows, tick)?;
        rows.dedup();
        self.universal_rows = rows;
        Ok(bytes)
    }

    /// Populates `top_pure_univ`, `top_emit`, and `top_alls` for a rooted index under the
    /// caller's cooperative stop predicate (`tick`) and temporary/retained scratch budget
    /// (`admit(bytes, true)` to grow, `admit(bytes, false)` to release). Returns the retained
    /// capacity bytes of the three output vectors.
    pub(super) fn build_top_universals(
        &mut self,
        ix: &Index,
        tick: &mut impl FnMut(usize) -> Result<(), super::index::Halt>,
        admit: &mut impl FnMut(usize, bool) -> Result<(), super::index::Halt>,
        stop: &dyn Fn() -> bool,
    ) -> Result<usize, super::index::Halt> {
        use super::index::Halt;
        if self.root.is_none() {
            return Ok(0);
        }
        tick(1)?;

        fn sift_down<T: Ord + Copy>(v: &mut [T], mut i: usize, n: usize) {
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

        // In-place, zero-allocation polled sort and optional dedup. Small slices sort
        // directly; larger slices use heapsort polling `tick` at each sift and dedup step.
        fn sort_polled<T: Ord + Copy>(
            v: &mut Vec<T>,
            dedup: bool,
            tick: &mut impl FnMut(usize) -> Result<(), Halt>,
        ) -> Result<(), Halt> {
            let n = v.len();
            if n <= 128 {
                v.sort_unstable();
                if dedup {
                    v.dedup();
                }
                tick(n.max(1))?;
                return Ok(());
            }
            for i in (0..n / 2).rev() {
                tick(1)?;
                sift_down(v, i, n);
            }
            for end in (1..n).rev() {
                tick(1)?;
                v.swap(0, end);
                sift_down(v, 0, end);
            }
            if dedup {
                let mut w = 1usize;
                for r in 1..n {
                    tick(1)?;
                    if v[r] != v[w - 1] {
                        v[w] = v[r];
                        w += 1;
                    }
                }
                v.truncate(w);
            }
            Ok(())
        }

        fn push_admitted<T>(
            v: &mut Vec<T>,
            x: T,
            tracked: &mut usize,
            admit: &mut impl FnMut(usize, bool) -> Result<(), Halt>,
        ) -> Result<(), Halt> {
            let bound = vec_grow_bound(v).ok_or(Halt::Memory(usize::MAX))?;
            if bound > 0 {
                admit(bound, true)?;
            }
            let delta = vec_push_delta(v, x);
            if bound > 0 {
                *tracked = tracked.saturating_add(delta);
                if bound > delta {
                    let _ = admit(bound - delta, false);
                } else if delta > bound {
                    admit(delta - bound, true)?;
                }
            }
            Ok(())
        }

        fn insert_admitted(
            s: &mut FxHashSet<Ex>,
            x: Ex,
            tracked: &mut usize,
            admit: &mut impl FnMut(usize, bool) -> Result<(), Halt>,
        ) -> Result<bool, Halt> {
            let bound = set_insert_bound(s, &x).ok_or(Halt::Memory(usize::MAX))?;
            if bound > 0 {
                admit(bound, true)?;
            }
            let inserted = set_insert_delta(s, x);
            if bound > 0 {
                let delta = inserted.unwrap_or(0);
                *tracked = tracked.saturating_add(delta);
                if bound > delta {
                    let _ = admit(bound - delta, false);
                } else if delta > bound {
                    admit(delta - bound, true)?;
                }
            }
            Ok(inserted.is_some())
        }

        let is_pure = |d: &DlIx,
                       e: Ex,
                       tick: &mut dyn FnMut(usize) -> Result<(), Halt>|
         -> Result<bool, Halt> {
            let h = ix.head(e);
            if !matches!(h.node, Node::Forall(..) | Node::Fresh(_))
                || !ix.conj_of(h).is_empty()
                || !ix.disjoint_of(h).is_empty()
                || d.by_body.contains_key(&e)
                || d.witnesses.contains_key(&e)
                || d.atmost.contains_key(&e)
                || d.lazy_by_guard.contains_key(&e)
                || d.ne_of.contains_key(&e)
                || d.quals_of.contains_key(&e)
                || d.self_atoms.binary_search(&e).is_ok()
                || d.is_least(e)
                || d.hyp.contains_key(&e)
                || d.of_hyp.contains_key(&e)
                || d.root == Some(e)
            {
                return Ok(false);
            }
            for &(s, _) in ix.exist_of(h) {
                tick(1)?;
                if ix.roles.inv(s).is_none() {
                    return Ok(false);
                }
            }
            for &(_, b, _) in &d.self_quals {
                tick(1)?;
                if b == e {
                    return Ok(false);
                }
            }
            Ok(true)
        };

        let mut visited = FxHashSet::default();
        let mut visited_bytes = 0usize;
        insert_admitted(&mut visited, TOP, &mut visited_bytes, admit)?;
        let mut pure_univ = Vec::new();
        let mut pure_univ_bytes = 0usize;
        let mut emit = Vec::new();
        let mut emit_bytes = 0usize;

        for &t in ix.told_of(ix.head(TOP)) {
            tick(1)?;
            if insert_admitted(&mut visited, t, &mut visited_bytes, admit)? {
                if is_pure(self, t, tick)? {
                    push_admitted(&mut pure_univ, t, &mut pure_univ_bytes, admit)?;
                } else {
                    push_admitted(&mut emit, t, &mut emit_bytes, admit)?;
                }
            }
        }
        // `pure_univ` itself serves as the BFS queue before being sorted, avoiding a duplicate
        // queue allocation.
        let mut qi = 0usize;
        while qi < pure_univ.len() {
            tick(1)?;
            let e = pure_univ[qi];
            qi += 1;
            for &t in ix.told_of(ix.head(e)) {
                tick(1)?;
                if insert_admitted(&mut visited, t, &mut visited_bytes, admit)? {
                    if is_pure(self, t, tick)? {
                        push_admitted(&mut pure_univ, t, &mut pure_univ_bytes, admit)?;
                    } else {
                        push_admitted(&mut emit, t, &mut emit_bytes, admit)?;
                    }
                }
            }
        }
        drop(visited);
        let _ = admit(visited_bytes, false);

        sort_polled(&mut pure_univ, false, tick)?;
        sort_polled(&mut emit, false, tick)?;

        let mut direct_top = Vec::new();
        let mut direct_top_bytes = 0usize;
        let mut err: Option<Halt> = None;
        for_each_all(ix, TOP, |t, c| {
            if let Err(e) = tick(1)
                .and_then(|()| push_admitted(&mut direct_top, (t, c), &mut direct_top_bytes, admit))
            {
                err = Some(e);
                return false;
            }
            true
        });
        if let Some(e) = err {
            return Err(e);
        }
        sort_polled(&mut direct_top, false, tick)?;

        let mut top_alls = Vec::new();
        let mut top_alls_bytes = 0usize;
        for &e in &pure_univ {
            tick(1)?;
            for_each_all(ix, e, |t, c| {
                if let Err(er) = tick(1) {
                    err = Some(er);
                    return false;
                }
                if c != TOP
                    && direct_top.binary_search(&(t, c)).is_err()
                    && let Err(er) =
                        push_admitted(&mut top_alls, (t, c), &mut top_alls_bytes, admit)
                {
                    err = Some(er);
                    return false;
                }
                true
            });
            if let Some(er) = err {
                return Err(er);
            }
        }
        drop(direct_top);
        let _ = admit(direct_top_bytes, false);

        sort_polled(&mut top_alls, true, tick)?;
        if top_alls.len() < top_alls.capacity() {
            let shrunk = top_alls
                .len()
                .checked_mul(std::mem::size_of::<(Role, Ex)>())
                .ok_or(Halt::Memory(usize::MAX))?;
            if admit(shrunk, true).is_ok() {
                top_alls.shrink_to_fit();
                let actual = top_alls
                    .capacity()
                    .checked_mul(std::mem::size_of::<(Role, Ex)>())
                    .ok_or(Halt::Memory(usize::MAX))?;
                let _ = admit(
                    top_alls_bytes.saturating_add(shrunk).saturating_sub(actual),
                    false,
                );
                top_alls_bytes = actual;
            }
        }

        if stop() {
            return Err(Halt::Stopped);
        }

        let retained = pure_univ_bytes
            .checked_add(emit_bytes)
            .and_then(|n| n.checked_add(top_alls_bytes))
            .ok_or(Halt::Memory(usize::MAX))?;
        self.top_pure_univ = pure_univ;
        self.top_emit = emit;
        self.top_alls = top_alls;
        Ok(retained)
    }

    /// Whether `e` is a pure top-universal omitted from per-constant rooted seeding (item 1284).
    #[inline]
    pub(super) fn is_top_pure_univ(&self, e: Ex) -> bool {
        self.top_pure_univ.binary_search(&e).is_ok()
    }

    /// Whether every table of the run that a kept context reads is keyed by an
    /// expression that the context holds, so that [`DlIx::changed`] finds what an edit
    /// changes for it (roadmap item 753): a run without counting, a root or the order
    /// between number restrictions, whose tables by qualified role, of at-most
    /// restrictions, disjoint roles and minimums are empty.
    pub fn keyed_by_expressions(&self) -> bool {
        !self.counting
            && !self.order
            && self.root.is_none()
            && self.consts.is_empty()
            && self.quals.is_empty()
            && self.atmosts.is_empty()
            && self.lazy.is_empty()
            && self.lazy_by_guard.is_empty()
            && self.counting_rules.is_none()
            && self.rdis.is_empty()
            && self.ne_of.is_empty()
            && self.blockers.is_empty()
            && self.skip_weaken.is_empty()
            && self.witnesses.is_empty()
            && self.nom.is_none()
            && self.card.is_none()
    }

    /// Whether a Tier D run may retain its contexts for incremental comparison across
    /// edits (roadmap item 753): any unrooted run (non-counting or counting, cautious
    /// or eager), since rooted runs rewrite and merge constants in a global root context.
    pub fn incremental_comparable(&self) -> bool {
        if self.theory.is_some() {
            return false;
        }
        if self.counting {
            self.root.is_none() && self.consts.is_empty()
        } else {
            self.keyed_by_expressions()
        }
    }

    /// Whether kept contexts saturated under `old` read identical global Tier D tables
    /// here when they hold no expression marked by [`DlIx::changed`] (roadmap item 753).
    /// Returns `None` if `stop` fires during cooperative polling.
    pub fn same_tables_with_stop(&self, old: &DlIx, stop: &dyn Fn() -> bool) -> Option<bool> {
        if self.counting != old.counting
            || self.root.is_some()
            || old.root.is_some()
            || !self.consts.is_empty()
            || !old.consts.is_empty()
            || self.self_loops != old.self_loops
        {
            return Some(false);
        }
        let mut ticks = 0usize;
        if !slice_eq_poll(&self.irreflexive, &old.irreflexive, &mut ticks, stop)? {
            return Some(false);
        }
        #[cfg(test)]
        super::admission_test::hit(super::admission_test::Point::DlTableCompared);
        if stop() {
            return None;
        }
        if !self.counting {
            return Some(self.keyed_by_expressions() && old.keyed_by_expressions());
        }
        if self.base != old.base
            || self.order != old.order
            || self.lazy.len() != old.lazy.len()
            || self.self_of.len() != old.self_of.len()
            || self.ne_of.len() != old.ne_of.len()
            || self.blockers.len() != old.blockers.len()
            || self.skip_weaken.len() != old.skip_weaken.len()
            || self.witnesses.len() != old.witnesses.len()
            || !slice_eq_poll(&self.quals, &old.quals, &mut ticks, stop)?
            || !slice_eq_poll(&self.atmosts, &old.atmosts, &mut ticks, stop)?
            || !self
                .rdis
                .same_groups_with_stop(&old.rdis, &mut ticks, stop)?
            || !slice_eq_poll(&self.carry, &old.carry, &mut ticks, stop)?
            || !slice_eq_poll(&self.virt_univ_safe, &old.virt_univ_safe, &mut ticks, stop)?
            || !slice_eq_poll(&self.self_quals, &old.self_quals, &mut ticks, stop)?
            || !slice_eq_poll(&self.self_atoms, &old.self_atoms, &mut ticks, stop)?
            || !slice_eq_poll(&self.self_rows, &old.self_rows, &mut ticks, stop)?
        {
            return Some(false);
        }
        for ((ag, ab, ar, ah), (bg, bb, br, bh)) in self.lazy.iter().zip(&old.lazy) {
            if tick_changed(&mut ticks, stop) {
                return None;
            }
            if (ag, ab, ar) != (bg, bb, br) || !slice_eq_poll(ah, bh, &mut ticks, stop)? {
                return Some(false);
            }
        }
        for (k, v) in &self.self_of {
            if tick_changed(&mut ticks, stop) {
                return None;
            }
            if old.self_of.get(k) != Some(v) {
                return Some(false);
            }
        }
        for (k, v) in &self.ne_of {
            if tick_changed(&mut ticks, stop) {
                return None;
            }
            let Some(old) = old.ne_of.get(k) else {
                return Some(false);
            };
            if !slice_eq_poll(v, old, &mut ticks, stop)? {
                return Some(false);
            }
        }
        for (table, old) in [
            (&self.blockers, &old.blockers),
            (&self.skip_weaken, &old.skip_weaken),
        ] {
            for (k, v) in table {
                if tick_changed(&mut ticks, stop) {
                    return None;
                }
                let Some(old) = old.get(k) else {
                    return Some(false);
                };
                if !slice_eq_poll(v, old, &mut ticks, stop)? {
                    return Some(false);
                }
            }
        }
        for (k, v) in &self.witnesses {
            if tick_changed(&mut ticks, stop) {
                return None;
            }
            if old.witnesses.get(k) != Some(v) {
                return Some(false);
            }
        }
        let same_card = match (&self.card, &old.card) {
            (None, None) => true,
            (Some(a), Some(b)) => {
                let mut card_tick = |n: usize| -> Result<(), ()> {
                    ticks += n;
                    if ticks >= POLL_CHANGED {
                        ticks = 0;
                        if stop() {
                            return Err(());
                        }
                    }
                    Ok(())
                };
                match a.same_compact_mins_poll(
                    b,
                    u64::from(super::dl_norm::MAX_MIN),
                    &mut card_tick,
                ) {
                    Ok(same) => same,
                    Err(()) => return None,
                }
            }
            _ => false,
        };
        if !same_card {
            return Some(false);
        }
        Some(true)
    }

    /// Upper bound on peak scratch bytes that [`DlIx::changed`] allocates for the
    /// comparison with `old`: both pre-sized clause-key hash sets and their sorted head
    /// copies.
    pub fn changed_scratch<E>(
        &self,
        old: &DlIx,
        poll: &impl Fn() -> Result<(), E>,
    ) -> Result<usize, E> {
        let keys = |d: &DlIx| -> Result<usize, E> {
            let mut bytes = hash_table_bytes(d.clauses.len(), std::mem::size_of::<ClauseKey<'_>>());
            for clauses in d.clauses.chunks(POLL_CHANGED) {
                poll()?;
                for (_, head) in clauses {
                    bytes = bytes.saturating_add(std::mem::size_of_val(&**head));
                }
            }
            Ok(bytes)
        };
        Ok(keys(old)?.saturating_add(keys(self)?))
    }

    /// Marks in `changed`, which covers the expressions of `old`, each expression that
    /// keys other rules here than in `old`: one in the body of a clause that only one of
    /// the two has, one with another hypothetical successor or successor core, and one
    /// that the order of atoms ranks differently.
    #[cfg(test)]
    pub fn changed<E>(
        &self,
        old: &DlIx,
        changed: &mut [bool],
        poll: &impl Fn() -> Result<(), E>,
    ) -> Result<(), E> {
        self.changed_with_heads(old, None, changed, poll)
    }

    pub(super) fn changed_with_heads<E>(
        &self,
        old: &DlIx,
        old_heads: Option<&[super::index::Head]>,
        changed: &mut [bool],
        poll: &impl Fn() -> Result<(), E>,
    ) -> Result<(), E> {
        fn keys<'a, E>(
            d: &'a DlIx,
            work: &mut ChangedPoll<'_, impl Fn() -> Result<(), E>>,
        ) -> Result<HashTable<ClauseKey<'a>>, E> {
            let mut set = HashTable::with_capacity(d.clauses.len());
            for (body, head) in &d.clauses {
                work.tick(1)?;
                let key = ClauseKey::new(body, head, work)?;
                if !key.in_table(&set, work)? {
                    set.insert_unique(key.fingerprint, key, |key| key.fingerprint);
                }
            }
            Ok(set)
        }
        let mut work = ChangedPoll { ticks: 0, poll };
        let a = keys(old, &mut work)?;
        #[cfg(test)]
        super::admission_test::hit(super::admission_test::Point::DlClauseKeysBuilt);
        poll()?;
        let b = keys(self, &mut work)?;
        for (from, other) in [(&a, &b), (&b, &a)] {
            // Check common keys too: symmetric_difference can skip arbitrarily many
            // equal clauses before yielding the next changed clause.
            for key in from {
                work.tick(1)?;
                if !key.in_table(other, &mut work)? {
                    for &e in key.body {
                        work.tick(1)?;
                        if let Some(c) = changed.get_mut(e as usize) {
                            *c = true;
                        }
                    }
                }
            }
            #[cfg(test)]
            super::admission_test::hit(super::admission_test::Point::DlClauseDifferenceWalked);
            poll()?;
        }
        for (e, c) in changed.iter_mut().enumerate() {
            let e = e as Ex;
            work.tick(1)?;
            *c |= self.hyp.get(&e) != old.hyp.get(&e)
                || self.is_least(e) != old.is_least(e)
                || match (self.cores.get(&e), old.cores.get(&e)) {
                    (Some(a), Some(b)) => !work.eq(a, b)?,
                    (None, None) => false,
                    _ => true,
                };
        }
        match (self.card.as_deref(), old.card.as_deref()) {
            (None, None) => {}
            (Some(a), Some(b)) => {
                let equal = a.equals_poll(b, &mut |n| work.tick(n))?;
                if !equal {
                    b.mark_triggers_poll(old_heads, changed, &mut |n| work.tick(n))?;
                    a.mark_triggers_poll(old_heads, changed, &mut |n| work.tick(n))?;
                }
            }
            (Some(c), None) | (None, Some(c)) => {
                c.mark_triggers_poll(old_heads, changed, &mut |n| work.tick(n))?;
            }
        }
        Ok(())
    }

    /// The roles whose literals can hold over a successor term, closed upwards. A term's
    /// literals are its existential restriction's role, the qualified roles `S_B` whose S
    /// is above a carried role, their inverses when S's inverse is, and the roles of the
    /// terms it is merged with. Merging the predecessor with a successor term gives the
    /// predecessor the inverses of that term's roles, which only an at-most restriction
    /// that counts the predecessor can do.
    fn carried(&self, ix: &Index, roles: &[Role]) -> Vec<bool> {
        let total = self.base as usize + 2 * self.quals.len();
        let mut g = vec![false; total];
        for &r in roles {
            g[r as usize] = true;
        }
        loop {
            let before = g.iter().filter(|&&b| b).count();
            for t in 0..self.base as usize {
                if g[t] {
                    for &s in ix.roles.sup.get(t).map_or(&[][..], |v| v.as_slice()) {
                        g[s as usize] = true;
                    }
                }
            }
            for (k, &(r, _)) in self.quals.iter().enumerate() {
                let q = self.base as usize + 2 * k;
                if g[r as usize] {
                    g[q] = true;
                }
                if ix.roles.inv(r).is_some_and(|i| g[i as usize]) {
                    g[q + 1] = true;
                }
            }
            if self
                .atmosts
                .iter()
                .map(|&(_, _, q)| q)
                .chain(self.lazy.iter().map(|&(_, _, q, _)| q))
                .any(|q| self.inv(ix, q).is_some_and(|i| g[i as usize]))
            {
                for t in 0..total {
                    if g[t]
                        && let Some(i) = self.inv(ix, t as Role)
                    {
                        g[i as usize] = true;
                    }
                }
            }
            if g.iter().filter(|&&b| b).count() == before {
                return g;
            }
        }
    }

    /// Populates `self.virt_univ_safe` and `self.virt_univ_safe_any` for cautious unrooted
    /// virtual universal-over-Skolem premises when `self.counting == true`, under cooperative
    /// stop polling (`tick`) and scoped memory admission (`admit`). Any ordinary role
    /// participating in `atmosts`, `lazy`, `quals`, `self_of`, `self_quals`, or `ne_of`
    /// witnesses — together with its entire connected component under subroles, superroles,
    /// and inverses — is marked unsafe in linear `O(V + E)` time via a pre-admitted
    /// connected-component traversal, releasing all temporary buffers on both success and
    /// error. Returns the retained capacity bytes of `self.virt_univ_safe`.
    pub(super) fn build_virt_univ_safe(
        &mut self,
        ix: &Index,
        tick: &mut impl FnMut(usize) -> Result<(), super::index::Halt>,
        admit: &mut impl FnMut(usize, bool) -> Result<(), super::index::Halt>,
    ) -> Result<usize, super::index::Halt> {
        use super::index::Halt;
        use std::mem::size_of;

        let n = ix.roles.sup.len();
        if !self.counting || self.root.is_some() || n == 0 {
            self.virt_univ_safe.clear();
            self.virt_univ_safe_any = false;
            return Ok(0);
        }
        let _ = Role::try_from(n - 1).map_err(|_| Halt::Memory(usize::MAX))?;

        let safe_bytes = n
            .checked_mul(size_of::<bool>())
            .ok_or(Halt::Memory(usize::MAX))?;
        let stack_bytes = n
            .checked_mul(size_of::<Role>())
            .ok_or(Halt::Memory(usize::MAX))?;
        let seed_bytes = safe_bytes
            .checked_add(stack_bytes)
            .ok_or(Halt::Memory(usize::MAX))?;
        admit(seed_bytes, true)?;

        let mut safe = vec![true; n];
        let mut stack: Vec<Role> = Vec::with_capacity(n);
        let mut csr_bytes = 0usize;

        let res: Result<bool, Halt> = (|| {
            let mut unsafe_count = 0usize;
            let mark =
                |r: Role, safe: &mut [bool], stack: &mut Vec<Role>, unsafe_count: &mut usize| {
                    let ri = r as usize;
                    if ri < n && safe[ri] {
                        safe[ri] = false;
                        *unsafe_count += 1;
                        stack.push(r);
                    }
                    if let Some(inv) = ix.roles.inv(r) {
                        let ii = inv as usize;
                        if ii < n && safe[ii] {
                            safe[ii] = false;
                            *unsafe_count += 1;
                            stack.push(inv);
                        }
                    }
                };
            let mark_maybe_qual =
                |q: Role, safe: &mut [bool], stack: &mut Vec<Role>, unsafe_count: &mut usize| {
                    let base = if q < self.base {
                        Some(q)
                    } else {
                        self.quals
                            .get(((q - self.base) / 2) as usize)
                            .map(|&(r, _)| r)
                    };
                    if let Some(r) = base {
                        mark(r, safe, stack, unsafe_count);
                    }
                };

            for &(_, _, q) in &self.atmosts {
                tick(1)?;
                mark_maybe_qual(q, &mut safe, &mut stack, &mut unsafe_count);
            }
            for &(_, _, q, _) in &self.lazy {
                tick(1)?;
                mark_maybe_qual(q, &mut safe, &mut stack, &mut unsafe_count);
            }
            for &(r, _) in &self.quals {
                tick(1)?;
                mark(r, &mut safe, &mut stack, &mut unsafe_count);
            }
            for &q in self.self_of.keys() {
                tick(1)?;
                mark_maybe_qual(q, &mut safe, &mut stack, &mut unsafe_count);
            }
            for &(r, _, _) in &self.self_quals {
                tick(1)?;
                mark(r, &mut safe, &mut stack, &mut unsafe_count);
            }
            for es in self.ne_of.values() {
                tick(1)?;
                for &e in es {
                    tick(1)?;
                    if let Some(r) = role_of(ix, e) {
                        mark(r, &mut safe, &mut stack, &mut unsafe_count);
                    }
                }
            }

            if stack.is_empty() {
                return Ok(true);
            }

            // Count reverse adjacency edges (subrole edges `t -> s` for `t in sup[s]`, plus any
            // asymmetric inverse edge) with zero allocation so CSR buffers are pre-admitted.
            let mut rev_edges = 0usize;
            for (s, sups) in ix.roles.sup.iter().enumerate() {
                tick(1)?;
                for &t in sups {
                    tick(1)?;
                    let ti = t as usize;
                    if ti < n && ti != s {
                        rev_edges = rev_edges.checked_add(1).ok_or(Halt::Memory(usize::MAX))?;
                    }
                }
                if let Some(inv) = ix.roles.inv(s as Role) {
                    let ii = inv as usize;
                    if ii < n && ii != s && ix.roles.inv(inv) != Some(s as Role) {
                        rev_edges = rev_edges.checked_add(1).ok_or(Halt::Memory(usize::MAX))?;
                    }
                }
            }
            let _ = u32::try_from(rev_edges).map_err(|_| Halt::Memory(usize::MAX))?;

            let offs_bytes = n
                .checked_add(1)
                .and_then(|len| len.checked_mul(size_of::<u32>()))
                .ok_or(Halt::Memory(usize::MAX))?;
            let cursor_bytes = n
                .checked_mul(size_of::<u32>())
                .ok_or(Halt::Memory(usize::MAX))?;
            let edges_bytes = rev_edges
                .checked_mul(size_of::<Role>())
                .ok_or(Halt::Memory(usize::MAX))?;
            let needed_csr = offs_bytes
                .checked_add(cursor_bytes)
                .and_then(|b| b.checked_add(edges_bytes))
                .ok_or(Halt::Memory(usize::MAX))?;
            admit(needed_csr, true)?;
            csr_bytes = needed_csr;

            let mut sub_offs = vec![0u32; n + 1];
            for (s, sups) in ix.roles.sup.iter().enumerate() {
                tick(1)?;
                for &t in sups {
                    tick(1)?;
                    let ti = t as usize;
                    if ti < n && ti != s {
                        sub_offs[ti + 1] += 1;
                    }
                }
                if let Some(inv) = ix.roles.inv(s as Role) {
                    let ii = inv as usize;
                    if ii < n && ii != s && ix.roles.inv(inv) != Some(s as Role) {
                        sub_offs[ii + 1] += 1;
                    }
                }
            }
            for i in 0..n {
                tick(1)?;
                sub_offs[i + 1] += sub_offs[i];
            }
            let mut sub_cursor = Vec::with_capacity(n);
            sub_cursor.extend_from_slice(&sub_offs[..n]);
            let mut sub_edges = vec![0 as Role; rev_edges];
            for (s, sups) in ix.roles.sup.iter().enumerate() {
                tick(1)?;
                let sr = s as Role;
                for &t in sups {
                    tick(1)?;
                    let ti = t as usize;
                    if ti < n && ti != s {
                        let pos = sub_cursor[ti] as usize;
                        sub_edges[pos] = sr;
                        sub_cursor[ti] = (pos + 1) as u32;
                    }
                }
                if let Some(inv) = ix.roles.inv(s as Role) {
                    let ii = inv as usize;
                    if ii < n && ii != s && ix.roles.inv(inv) != Some(s as Role) {
                        let pos = sub_cursor[ii] as usize;
                        sub_edges[pos] = sr;
                        sub_cursor[ii] = (pos + 1) as u32;
                    }
                }
            }
            drop(sub_cursor);

            while let Some(u) = stack.pop() {
                tick(1)?;
                let ui = u as usize;
                if let Some(inv) = ix.roles.inv(u) {
                    let ii = inv as usize;
                    if ii < n && safe[ii] {
                        safe[ii] = false;
                        unsafe_count += 1;
                        stack.push(inv);
                    }
                }
                if let Some(sups) = ix.roles.sup.get(ui) {
                    for &t in sups {
                        tick(1)?;
                        let ti = t as usize;
                        if ti < n && safe[ti] {
                            safe[ti] = false;
                            unsafe_count += 1;
                            stack.push(t);
                        }
                    }
                }
                let start = sub_offs[ui] as usize;
                let end = sub_offs[ui + 1] as usize;
                for &sub_r in &sub_edges[start..end] {
                    tick(1)?;
                    let si = sub_r as usize;
                    if si < n && safe[si] {
                        safe[si] = false;
                        unsafe_count += 1;
                        stack.push(sub_r);
                    }
                }
            }
            drop(sub_edges);
            drop(sub_offs);
            Ok(unsafe_count < n)
        })();

        drop(stack);
        let temp_bytes = stack_bytes.saturating_add(csr_bytes);
        if temp_bytes > 0 {
            let _ = admit(temp_bytes, false);
        }
        match res {
            Ok(any_safe) => {
                self.virt_univ_safe = safe;
                self.virt_univ_safe_any = any_safe;
                Ok(safe_bytes)
            }
            Err(e) => {
                drop(safe);
                if safe_bytes > 0 {
                    let _ = admit(safe_bytes, false);
                }
                Err(e)
            }
        }
    }

    /// With counting, whether a role literal below t can hold over a successor term, so
    /// that a clause with the body atom `t(y, x)` can meet a predecessor.
    #[inline]
    pub(super) fn carries(&self, t: Role) -> bool {
        !self.counting || self.carry.get(t as usize).copied().unwrap_or(false)
    }

    /// Whether at least one ordinary role is safe for virtual universal-over-Skolem premises
    /// in a counting unrooted run.
    #[inline]
    pub(super) fn has_virt_univ_safe_role(&self) -> bool {
        self.virt_univ_safe_any
    }

    /// Whether role `r` is safe for virtual universal-over-Skolem premises: always true for
    /// ordinary roles when `!self.counting`, and true under `self.counting` only when `r` is
    /// isolated from every counting, qualification, self-count, and minimum-witness inequality
    /// interface under subroles, superroles, and inverses.
    #[inline]
    pub(super) fn virt_univ_role_safe(&self, r: Role) -> bool {
        r < self.base
            && (!self.counting
                || self
                    .virt_univ_safe
                    .get(r as usize)
                    .copied()
                    .unwrap_or(false))
    }

    /// Whether existential Skolem function `f` is safe for virtual universal-over-Skolem
    /// premises. Under `self.counting`, `f`'s existential role must satisfy
    /// [`DlIx::virt_univ_role_safe`], guaranteeing `f` never participates in `Eq`/`Ne`
    /// merging, `known`/`again` certificates, or multi-role counting `Pred` expansion.
    #[inline]
    pub(super) fn virt_univ_fun_safe(&self, ix: &Index, f: Ex) -> bool {
        !self.counting || role_of(ix, f).is_some_and(|r| self.virt_univ_role_safe(r))
    }

    #[inline]
    pub(super) fn may_have_universal(&self, e: Ex) -> bool {
        self.has_universal
            .get(e as usize / 64)
            .is_none_or(|word| word & (1 << (e % 64)) != 0)
    }

    pub fn bytes_poll<E>(&self, tick: &mut impl FnMut(usize) -> Result<(), E>) -> Result<usize, E> {
        let mut total = self.theory.as_ref().map_or(0, |t| t.bytes())
            + table_bytes(self.hyp.capacity(), 8) * 2
            + self.reach.len()
            + std::mem::size_of_val(self.has_universal.as_ref())
            + self.universal_rows.capacity() * size_of::<(Role, Ex, Ex)>()
            + self.quals.capacity() * 8
            + table_bytes(self.quals_of.capacity(), 32)
            + table_bytes(self.atmost.capacity(), 12)
            + self.atmosts.capacity() * 12
            + self.lazy.capacity() * std::mem::size_of::<LazyIx>()
            + table_bytes(self.lazy_by_guard.capacity(), 32)
            + table_bytes(self.self_of.capacity(), 8)
            + self.self_quals.capacity() * 12
            + self.self_atoms.capacity() * 4
            + self.self_rows.capacity() * 8
            + self
                .counting_rules
                .as_deref()
                .map_or(0, CountingRules::bytes)
            + self.rdis.bytes_poll(tick)?
            + self.irreflexive.capacity()
            + self.carry.capacity()
            + self.virt_univ_safe.capacity()
            + self.consts.capacity() * 8
            + self.nom.as_deref().map_or(0, NomIx::bytes)
            + table_bytes(self.ne_of.capacity(), 32)
            + table_bytes(self.blockers.capacity(), 24)
            + table_bytes(self.skip_weaken.capacity(), 24)
            + table_bytes(self.witnesses.capacity(), 8)
            + self.least.capacity()
            + self.top_pure_univ.capacity() * 4
            + self.top_emit.capacity() * 4
            + self.top_alls.capacity() * 8
            + self
                .guards
                .as_deref()
                .map_or(0, super::dl_absorb::GuardIx::bytes);
        if let Some(card) = self.card.as_deref() {
            total = total.saturating_add(card.bytes_poll(tick)?);
        }
        for (_, _, _, h) in &self.lazy {
            tick(1)?;
            total += h.len() * 4;
        }
        for v in self.lazy_by_guard.values() {
            tick(1)?;
            total += v.capacity() * 4;
        }
        for (b, h) in &self.clauses {
            tick(1)?;
            total += 40 + (b.len() + h.len()) * 4;
        }
        for v in self.by_body.values() {
            tick(1)?;
            total += 48 + v.capacity() * 4;
        }
        for s in &self.sets {
            tick(1)?;
            total += 24 + s.capacity() * 4;
        }
        for c in self.cores.values() {
            tick(1)?;
            total += 24 + c.len() * 4;
        }
        for v in self.by_succ.values() {
            tick(1)?;
            total += 32 + v.capacity() * 4;
        }
        for v in &self.below {
            tick(1)?;
            total += 24 + v.capacity() * 4;
        }
        for v in self.ne_of.values() {
            tick(1)?;
            total += v.capacity() * 4;
        }
        for v in self.blockers.values() {
            tick(1)?;
            total += v.len() * 4;
        }
        for v in self.skip_weaken.values() {
            tick(1)?;
            total += v.len() * 4;
        }
        Ok(total)
    }

    pub fn logical_bytes(&self) -> usize {
        self.theory.as_ref().map_or(0, |t| t.bytes())
            + self
                .clauses
                .iter()
                .map(|(b, h)| 40 + (b.len() + h.len()) * 4)
                .sum::<usize>()
            + self
                .by_body
                .values()
                .map(|v| 48 + v.len() * 4)
                .sum::<usize>()
            + self.sets.iter().map(|s| 24 + s.len() * 4).sum::<usize>()
            + table_bytes(self.hyp.len(), 8) * 2
            + self.cores.values().map(|c| 24 + c.len() * 4).sum::<usize>()
            + self
                .by_succ
                .values()
                .map(|v| 32 + v.len() * 4)
                .sum::<usize>()
            + self.reach.len()
            + std::mem::size_of_val(self.has_universal.as_ref())
            + self.universal_rows.len() * size_of::<(Role, Ex, Ex)>()
            + self.below.iter().map(|v| 24 + v.len() * 4).sum::<usize>()
            + self.quals.len() * 8
            + table_bytes(self.quals_of.len(), 32)
            + table_bytes(self.atmost.len(), 12)
            + self.atmosts.len() * 12
            + self.lazy.len() * std::mem::size_of::<LazyIx>()
            + self
                .lazy
                .iter()
                .map(|(_, _, _, h)| h.len() * 4)
                .sum::<usize>()
            + table_bytes(self.lazy_by_guard.len(), 32)
            + table_bytes(self.self_of.len(), 8)
            + self.self_quals.len() * 12
            + self.self_atoms.len() * 4
            + self.self_rows.len() * 8
            + self
                .lazy_by_guard
                .values()
                .map(|v| v.len() * 4)
                .sum::<usize>()
            + self
                .counting_rules
                .as_deref()
                .map_or(0, CountingRules::logical_bytes)
            + self.rdis.logical_bytes()
            + self.irreflexive.len()
            + self.carry.len()
            + self.virt_univ_safe.len()
            + self.consts.len() * 8
            + self.nom.as_deref().map_or(0, NomIx::bytes)
            + self.top_pure_univ.len() * 4
            + self.top_emit.len() * 4
            + self.top_alls.len() * 8
            + table_bytes(self.ne_of.len(), 32)
            + self.ne_of.values().map(|v| v.len() * 4).sum::<usize>()
            + table_bytes(self.blockers.len(), 24)
            + self.blockers.values().map(|v| v.len() * 4).sum::<usize>()
            + table_bytes(self.skip_weaken.len(), 24)
            + self
                .skip_weaken
                .values()
                .map(|v| v.len() * 4)
                .sum::<usize>()
            + table_bytes(self.witnesses.len(), 8)
            + self.least.len()
            + self
                .card
                .as_deref()
                .map_or(0, super::dl_card::CardIx::logical_bytes)
            + self
                .guards
                .as_deref()
                .map_or(0, super::dl_absorb::GuardIx::logical_bytes)
    }

    /// Whether the optional generated weakening `d → t` is skipped on non-unit premises.
    #[inline]
    fn skips_weaken(&self, d: Ex, t: Ex) -> bool {
        self.skip_weaken
            .get(&d)
            .is_some_and(|vs| vs.binary_search(&t).is_ok())
    }

    /// The core of the successor that the EL rules give e.
    pub(super) fn core(&self, e: Ex) -> &[Ex] {
        self.cores.get(&e).map_or(&[][..], |c| c)
    }

    /// Whether `a` is the name of a minimum of a run that orders its number restrictions.
    #[inline]
    pub fn is_least(&self, a: Ex) -> bool {
        self.least.get(a as usize).copied().unwrap_or(false)
    }

    /// Whether `me` is the root of a rooted run.
    #[inline]
    pub fn is_root(&self, me: Ex) -> bool {
        self.root == Some(me)
    }

    /// Whether a universal on `t` can meet a successor.
    #[inline]
    fn reaches(&self, t: Role) -> bool {
        self.reach.get(t as usize).copied().unwrap_or(false)
    }

    /// Whether `a` is in the core of the successor that the EL rules give e.
    #[inline]
    fn in_core(&self, e: Ex, a: Ex) -> bool {
        a == TOP
            || self
                .cores
                .get(&e)
                .is_some_and(|c| c.binary_search(&a).is_ok())
    }

    /// Whether r is below s: through the index's hierarchy, and a qualified role only below
    /// itself.
    #[inline]
    pub(super) fn sub(&self, ix: &Index, r: Role, s: Role) -> bool {
        if r >= self.base || s >= self.base {
            r == s
        } else {
            ix.roles.sub(r, s)
        }
    }

    /// Whether the rooted rules forbid loops on this role.
    pub(super) fn is_irreflexive(&self, r: Role) -> bool {
        self.irreflexive.get(r as usize) == Some(&true)
    }

    /// The inverse of a role.
    #[inline]
    pub(super) fn inv(&self, ix: &Index, r: Role) -> Option<Role> {
        if r >= self.base {
            Some(r ^ 1)
        } else {
            ix.roles.inv(r)
        }
    }
}

/// Which work-bound guard first requested a stop for a Tier D run.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(u8)]
pub(crate) enum WorkStopGuard {
    #[default]
    None = 0,
    /// Hard total-work limit (`work > work_limit`, including fixed bounds, Option 2's
    /// `2^25` ceiling, and `past(n)`).
    TotalLimit = 1,
    /// Option 2 root-derivation guard (`root_work > R`, evaluated at a `2^16` sample).
    RootWork = 2,
    /// Option 2 post-warmup absolute queue guard (`work >= W && raw_queue > Qmax`).
    QueueAbs = 3,
    /// Option 2 post-warmup queue-ratio guard (`work >= W && 10 * raw_queue > 3 * raw_pushed`).
    QueueRatio = 4,
    /// Product width-limit exhaustion (`too_wide`).
    WidthExhausted = 5,
    /// Unconditional forced exhaustion (`Found::over`, e.g., late-unit containment or
    /// at-most expansion).
    ForcedExhaust = 6,
}

impl WorkStopGuard {
    pub(crate) fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::TotalLimit,
            2 => Self::RootWork,
            3 => Self::QueueAbs,
            4 => Self::QueueRatio,
            5 => Self::WidthExhausted,
            6 => Self::ForcedExhaust,
            _ => Self::None,
        }
    }

    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::TotalLimit => "total_limit",
            Self::RootWork => "root_work",
            Self::QueueAbs => "queue_abs",
            Self::QueueRatio => "queue_ratio",
            Self::WidthExhausted => "width_exhausted",
            Self::ForcedExhaust => "forced_exhaust",
        }
    }
}

/// Option 2 (`rawQ`) adaptive rooted stopping parameters (immutable for a run).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct AdaptivePolicy {
    /// Sample cadence as a bit shift: `16` => every `2^16 = 65,536` total work.
    pub sample_shift: u32,
    /// Rational backlog ratio numerator (`3` in `3 / 10`).
    pub ratio_num: u32,
    /// Rational backlog ratio denominator (`10` in `3 / 10`), tested as
    /// `(raw_queue as u128) * (ratio_den as u128) > (raw_pushed as u128) * (ratio_num as u128)`.
    pub ratio_den: u32,
    /// Maximum root derivations (`dl_root::derive_covered`) before stopping (`2^19`).
    pub root_limit: usize,
    /// Minimum total work before queue backlog guards activate (`2^22`, inclusive).
    pub warmup_work: usize,
    /// Maximum resident clause-heap entries across all stores after warmup (`2^17`).
    pub queue_max: usize,
    /// Hard total-work ceiling (`2^25`), also mirrored into `DlRun::work_limit`.
    pub ceiling: usize,
}

impl AdaptivePolicy {
    pub const PROVISIONAL: Self = Self {
        sample_shift: 16, // 2^16 = 65,536
        ratio_num: 3,
        ratio_den: 10,
        root_limit: 1 << 19,  // 524,288
        warmup_work: 1 << 22, // 4,194,304
        queue_max: 1 << 17,   // 131,072
        ceiling: 1 << 25,     // 33,554,432
    };
}

/// Attempt metadata carried for streamed observe/enforce diagnostic rows.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct AdaptiveMeta {
    pub run_id: u64,
    pub attempt: u32,
    pub after_counting: bool,
    pub policy_name: &'static str,
    pub effective_cap: usize,
    pub mrepair: u8,
    pub threads: usize,
}

/// Boxed per-attempt state for Option 2 (`rawQ`) adaptive stopping and observe-only
/// diagnostics. Keeping this behind `Option<Box<AdaptiveState>>` keeps `DlRun` (and
/// idle `Saturation`) overhead to one pointer with zero heap allocations when off.
pub(super) struct AdaptiveState {
    policy: AdaptivePolicy,
    enforce: bool,
    diag: bool,
    meta: AdaptiveMeta,
    /// Derivations counted strictly at `dl_root::derive_covered` (after `st.bottom`).
    root_work: AtomicUsize,
    /// Resident clause-heap entries across all participating stores (`sum(store.queue.len())`).
    raw_queue: AtomicUsize,
    /// Cumulative successful clause-heap pushes across all participating stores (`P`).
    raw_pushed: AtomicUsize,
    /// Direct marker-repair work charges (`dl_root.rs`), tracked only when `diag` is on.
    mrepair_work: AtomicUsize,
    /// Latched first requesting guard (`WorkStopGuard` as `u8`), written only when `enforce`.
    stop_guard: AtomicU8,
    /// Total `work` at the exact moment `stop_guard` first latched.
    stop_requested_at: AtomicUsize,
    /// Latched first hypothetical guard in observe-only mode (`!enforce`).
    hypothetical_guard: AtomicU8,
    /// Total `work` at the exact moment `hypothetical_guard` first latched.
    hypothetical_at: AtomicUsize,
    /// Number of `2^sample_shift` sample crossings observed.
    samples: AtomicUsize,
    /// Set at the joined saturation boundary so post-saturation rounds (e.g. entangled
    /// individual marking) emit no late `ADAPTIVE-SAMPLE` rows and latch no policy guards.
    sampling_stopped: std::sync::atomic::AtomicBool,
    /// Set ONLY when `enforce` is active and a non-work stop has already won on a
    /// `partial = true` run, disarming adaptive work-bound enforcement for the subsequent
    /// individual-marking round without modifying fixed-limit or non-adaptive paths.
    enforce_disarmed: std::sync::atomic::AtomicBool,
}

impl AdaptiveState {
    fn new(policy: AdaptivePolicy, enforce: bool, diag: bool, meta: AdaptiveMeta) -> Self {
        debug_assert!(policy.sample_shift < usize::BITS);
        debug_assert!(policy.ceiling > 0);
        Self {
            policy,
            enforce,
            diag,
            meta,
            root_work: AtomicUsize::new(0),
            raw_queue: AtomicUsize::new(0),
            raw_pushed: AtomicUsize::new(0),
            mrepair_work: AtomicUsize::new(0),
            stop_guard: AtomicU8::new(WorkStopGuard::None as u8),
            stop_requested_at: AtomicUsize::new(0),
            hypothetical_guard: AtomicU8::new(WorkStopGuard::None as u8),
            hypothetical_at: AtomicUsize::new(0),
            samples: AtomicUsize::new(0),
            sampling_stopped: std::sync::atomic::AtomicBool::new(false),
            enforce_disarmed: std::sync::atomic::AtomicBool::new(false),
        }
    }

    #[inline]
    fn latch_stop(&self, guard: WorkStopGuard, at_work: usize) {
        if guard == WorkStopGuard::None {
            return;
        }
        if self.stop_guard.load(Ordering::Relaxed) != WorkStopGuard::None as u8 {
            return;
        }
        if self
            .stop_guard
            .compare_exchange(
                WorkStopGuard::None as u8,
                guard as u8,
                Ordering::Relaxed,
                Ordering::Relaxed,
            )
            .is_ok()
        {
            self.stop_requested_at.store(at_work, Ordering::Relaxed);
            #[cfg(test)]
            ON_ADAPTIVE_LATCH_TEST.with(|c| {
                if let Some(f) = c.borrow().as_ref() {
                    f(guard, at_work);
                }
            });
        }
    }

    #[inline]
    fn latch_hypothetical(&self, guard: WorkStopGuard, at_work: usize) {
        if guard == WorkStopGuard::None {
            return;
        }
        if self.hypothetical_guard.load(Ordering::Relaxed) != WorkStopGuard::None as u8 {
            return;
        }
        if self
            .hypothetical_guard
            .compare_exchange(
                WorkStopGuard::None as u8,
                guard as u8,
                Ordering::Relaxed,
                Ordering::Relaxed,
            )
            .is_ok()
        {
            self.hypothetical_at.store(at_work, Ordering::Relaxed);
        }
    }

    #[inline]
    fn latch_policy_guard(&self, guard: WorkStopGuard, at_work: usize) {
        if self.enforce {
            self.latch_stop(guard, at_work);
        } else {
            self.latch_hypothetical(guard, at_work);
        }
    }
}

#[cfg(test)]
type AdaptiveLatchHook = std::sync::Arc<dyn Fn(WorkStopGuard, usize) + Send + Sync>;
#[cfg(test)]
type AdaptiveSampleHook = std::sync::Arc<dyn Fn(usize, WorkStopGuard) + Send + Sync>;

#[cfg(test)]
thread_local! {
    static ROOTED_ADAPTIVE_BOUND_TEST: std::cell::Cell<Option<bool>> =
        const { std::cell::Cell::new(None) };
    static ROOTED_ADAPTIVE_DIAG_TEST: std::cell::Cell<Option<bool>> =
        const { std::cell::Cell::new(None) };
    static ROOTED_ADAPTIVE_POLICY_TEST: std::cell::Cell<Option<AdaptivePolicy>> =
        const { std::cell::Cell::new(None) };
    static ON_ADAPTIVE_LATCH_TEST: std::cell::RefCell<Option<AdaptiveLatchHook>> =
        const { std::cell::RefCell::new(None) };
    static ON_ADAPTIVE_SAMPLE_TEST: std::cell::RefCell<Option<AdaptiveSampleHook>> =
        const { std::cell::RefCell::new(None) };
    static ADAPTIVE_ALLOC_COUNT_TEST: std::cell::Cell<usize> =
        const { std::cell::Cell::new(0) };
}

/// Whether to enable the experimental adaptive rooted bound in a test.
pub(super) fn rooted_adaptive_bound() -> bool {
    #[cfg(test)]
    if let Some(on) = ROOTED_ADAPTIVE_BOUND_TEST.with(|c| c.get()) {
        return on;
    }
    false
}

/// Whether to observe the experimental adaptive rooted bound in a test.
pub(super) fn rooted_adaptive_diag() -> bool {
    #[cfg(test)]
    if let Some(on) = ROOTED_ADAPTIVE_DIAG_TEST.with(|c| c.get()) {
        return on;
    }
    false
}

/// Active [`AdaptivePolicy`] for the current thread (always [`AdaptivePolicy::PROVISIONAL`]
/// outside tests).
pub(super) fn active_adaptive_policy() -> AdaptivePolicy {
    #[cfg(test)]
    if let Some(p) = ROOTED_ADAPTIVE_POLICY_TEST.with(|c| c.get()) {
        return p;
    }
    AdaptivePolicy::PROVISIONAL
}

#[cfg(test)]
pub(super) fn with_rooted_adaptive_bound<R>(on: bool, f: impl FnOnce() -> R) -> R {
    struct Reset(Option<bool>);
    impl Drop for Reset {
        fn drop(&mut self) {
            ROOTED_ADAPTIVE_BOUND_TEST.with(|c| c.set(self.0));
        }
    }
    let prev = ROOTED_ADAPTIVE_BOUND_TEST.with(|c| c.replace(Some(on)));
    let _reset = Reset(prev);
    f()
}

#[cfg(test)]
pub(super) fn with_rooted_adaptive_diag<R>(on: bool, f: impl FnOnce() -> R) -> R {
    struct Reset(Option<bool>);
    impl Drop for Reset {
        fn drop(&mut self) {
            ROOTED_ADAPTIVE_DIAG_TEST.with(|c| c.set(self.0));
        }
    }
    let prev = ROOTED_ADAPTIVE_DIAG_TEST.with(|c| c.replace(Some(on)));
    let _reset = Reset(prev);
    f()
}

#[cfg(test)]
pub(super) fn with_rooted_adaptive_policy<R>(policy: AdaptivePolicy, f: impl FnOnce() -> R) -> R {
    struct Reset(Option<AdaptivePolicy>);
    impl Drop for Reset {
        fn drop(&mut self) {
            ROOTED_ADAPTIVE_POLICY_TEST.with(|c| c.set(self.0));
        }
    }
    let prev = ROOTED_ADAPTIVE_POLICY_TEST.with(|c| c.replace(Some(policy)));
    let _reset = Reset(prev);
    f()
}

#[cfg(test)]
pub(super) fn with_on_adaptive_latch<R>(
    hook: impl Fn(WorkStopGuard, usize) + Send + Sync + 'static,
    f: impl FnOnce() -> R,
) -> R {
    struct Reset(Option<AdaptiveLatchHook>);
    impl Drop for Reset {
        fn drop(&mut self) {
            ON_ADAPTIVE_LATCH_TEST.with(|c| *c.borrow_mut() = self.0.take());
        }
    }
    let prev = ON_ADAPTIVE_LATCH_TEST.with(|c| c.borrow_mut().replace(std::sync::Arc::new(hook)));
    let _reset = Reset(prev);
    f()
}

#[cfg(test)]
pub(super) fn with_on_adaptive_sample<R>(
    hook: impl Fn(usize, WorkStopGuard) + Send + Sync + 'static,
    f: impl FnOnce() -> R,
) -> R {
    struct Reset(Option<AdaptiveSampleHook>);
    impl Drop for Reset {
        fn drop(&mut self) {
            ON_ADAPTIVE_SAMPLE_TEST.with(|c| *c.borrow_mut() = self.0.take());
        }
    }
    let prev = ON_ADAPTIVE_SAMPLE_TEST.with(|c| c.borrow_mut().replace(std::sync::Arc::new(hook)));
    let _reset = Reset(prev);
    f()
}

#[cfg(test)]
pub(super) fn reset_adaptive_alloc_count() {
    ADAPTIVE_ALLOC_COUNT_TEST.with(|c| c.set(0));
}

#[cfg(test)]
pub(super) fn adaptive_alloc_count() -> usize {
    ADAPTIVE_ALLOC_COUNT_TEST.with(|c| c.get())
}

/// Harvested constant-equality pairs and their retained vector capacity in bytes.
#[cfg(test)]
pub(super) type MergedPairs = (Vec<(u32, u32)>, usize);

/// Rooted equality splitting mode for the current saturation epoch.
#[cfg(test)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(u8)]
pub(super) enum SplitMode {
    #[default]
    Disabled = 0,
    /// Always populate `best` from eligible empty-body root clauses; stop at post-activation
    /// probe once `dl.work() >= split_probe` (or eagerly on pure positive clauses when
    /// `split_probe == 0`).
    ProbeOnly = 1,
    /// Always populate `best`; stop eagerly on Priority-2 pure positive constant-equality
    /// disjunctions, and at post-activation probe for Priority-1 mixed clauses.
    EagerPureThenProbe = 2,
    /// Probe the original rooted ontology before trying universal-property cases.
    TopOnProbe = 3,
    /// Discover named equality split candidates at `split_probe`; if none is live, fall back
    /// to universal-property cases once `top_probe` is reached.
    ProbeOrTop = 4,
    /// Discover named equality split candidates and fire eagerly on Priority-2 pure positive
    /// constant-equality disjunctions; otherwise fall back to universal-property cases once
    /// `top_probe` is reached.
    EagerPureOrTop = 5,
}

#[cfg(test)]
impl SplitMode {
    #[inline]
    fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::ProbeOnly,
            2 => Self::EagerPureThenProbe,
            3 => Self::TopOnProbe,
            4 => Self::ProbeOrTop,
            5 => Self::EagerPureOrTop,
            _ => Self::Disabled,
        }
    }

    #[inline]
    pub(super) fn discovers_eq(self) -> bool {
        matches!(
            self,
            Self::ProbeOnly | Self::EagerPureThenProbe | Self::ProbeOrTop | Self::EagerPureOrTop
        )
    }

    #[inline]
    pub(super) fn eager_pure(self) -> bool {
        matches!(self, Self::EagerPureThenProbe | Self::EagerPureOrTop)
    }

    #[inline]
    pub(super) fn eq_at_probe(self) -> bool {
        matches!(
            self,
            Self::ProbeOnly | Self::EagerPureThenProbe | Self::ProbeOrTop
        )
    }

    #[inline]
    pub(super) fn allows_top(self) -> bool {
        matches!(
            self,
            Self::TopOnProbe | Self::ProbeOrTop | Self::EagerPureOrTop
        )
    }
}

/// Full-width candidate disjunctive constant equality discovered in the root context.
#[cfg(test)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct SplitCand {
    pub(crate) epoch: u32,
    /// 2 = pure positive constant-equality disjunction; 1 = mixed empty-body root clause
    pub(crate) prio: u8,
    pub(crate) head_len: u32,
    pub(crate) rank_lo: u32,
    pub(crate) rank_hi: u32,
    pub(crate) u_id: u32,
    pub(crate) v_id: u32,
    pub(crate) clause_id: u32,
}

#[cfg(test)]
impl SplitCand {
    #[inline]
    pub(crate) fn cmp_key(&self) -> (std::cmp::Reverse<u8>, u32, u32, u32) {
        (
            std::cmp::Reverse(self.prio),
            self.head_len,
            self.rank_lo,
            self.rank_hi,
        )
    }
}

/// Synchronized candidate discovery and immutable winning-stop payload slot (inline, 0 B heap).
#[cfg(test)]
#[derive(Default)]
pub(crate) struct SplitSlot {
    pub(crate) best: Option<SplitCand>,
    pub(crate) winner: Option<SplitCand>,
}

/// What a saturation with Tier D shares: the table of the clauses that contexts send one
/// another and the bytes of the clause stores.
#[derive(Default)]
pub struct DlRun {
    pub table: Table,
    /// the literals of a rooted run that the packed forms cannot hold
    pub lits: Lits,
    /// whether the Succ rule takes the eager strategy instead of the cautious one
    pub eager: bool,
    stores: AtomicUsize,
    /// the clause with an empty body and head, which an unsatisfiable context sends
    empty: OnceLock<u32>,
    /// the conclusions derived, kept or not, and the most the run may derive before it
    /// passes its budget, zero for no bound
    pub(super) work: AtomicUsize,
    work_limit: AtomicUsize,
    /// Remaining speculative work at the start of this attempt, including a zero allowance.
    pub(super) speculative_allowance: Option<usize>,
    /// the conclusions that the runs before this one derived since the last run that
    /// started again, whose contexts this run keeps, and which its bound counts with its
    /// own (roadmap item 990)
    carried: usize,
    /// set once the run passes its bound on derived conclusions
    worked: std::sync::Arc<std::sync::atomic::AtomicBool>,
    /// set once an inference was too wide to make, which passes the bound whatever the
    /// count is
    exhausted: std::sync::atomic::AtomicBool,
    /// the most choices of one product that the run makes before it passes its bound on
    /// derived conclusions, zero for no limit (roadmap item 1011)
    width_limit: AtomicUsize,
    /// row 1231's filtered marker repair, [`MREPAIR_ON`]
    /// with [`MREPAIR_CF`] (M-return-cf, item 1250), with [`MREPAIR_HOLDER`],
    /// [`MREPAIR_UNITS`] and [`MREPAIR_WIDE`] for measurements, and [`MREPAIR_NO_RETURN`]
    /// and [`MREPAIR_NO_REPLAY`] for the diagnostic's tests
    pub mrepair: u8,
    /// the marker repair's state of the run's contexts, made with its first use (item 1247)
    pub(super) mtab: std::sync::OnceLock<std::sync::Arc<super::dl_root::MTab>>,
    /// whether item 1061 phase 1 unit-only provenance-tagged shared root facts and
    /// constants-only successor replay deduplication are enabled for a test
    pub(super) shared_facts: bool,
    /// whether a context other than the root sends a root unit it holds to a predecessor
    /// other than the root as the root's own message (`Concl::RPred` with the root's table
    /// id) in place of Pred, item 1061's forwarding of facts. It holds only with
    /// [`DlRun::shared_facts`]
    pub(super) forward_facts: bool,
    /// Skip a constant-to-x rewrite when its new atom is already a query unit.
    pub(super) skip_known_eq_atoms: bool,
    /// whether Eq leaves out a rewriting whose rewritten literal is a live unit of the
    /// context's store (item 1406)
    pub(super) eq_units: bool,
    /// whether a rooted non-counting run leaves out conclusions (and partial fold unions)
    /// that a derivation-stable live clause of the context's store already subsumes,
    /// item 1435
    pub(super) rooted_subsumed: bool,
    /// Give head literals extra weight in the rooted clause queue.
    pub(super) weight_clause_heads: bool,
    /// Build block summaries for long subsumption postings in this run.
    pub(super) subsumption_blocks: bool,
    /// whether Eq scans every partner of `x ≈ u` instead of the ones the blocking admits,
    /// item 1521's test oracle
    pub(super) full_eq_scan: bool,
    /// whether item 1061 phase 2 root unit constant-equality discovery is active during
    /// the current saturation round (default off, disabled after the main round)
    #[cfg(test)]
    pub(super) merge: std::sync::atomic::AtomicBool,
    /// constant ID excluded from experimental merge discovery
    #[cfg(test)]
    pub(super) merge_skip: Option<u32>,
    /// winning merge-stop payload `(pairs, retained_vec_bytes)` moved in once after
    /// winning `STOP_MERGE` and taken by move after workers join; its bytes are carried
    /// in `Run::memory` via `DlGuard::commit`, not in `DlRun::bytes()`
    #[cfg(test)]
    merged: parking_lot::Mutex<Option<MergedPairs>>,
    /// active item 1075 equality-splitting mode (`SplitMode as u8`), disabled outside the
    /// primary saturation round
    #[cfg(test)]
    split_mode: std::sync::atomic::AtomicU8,
    /// work threshold after which post-activation probe splitting activates
    #[cfg(test)]
    split_probe: usize,
    /// work threshold after which universal-property case splitting activates
    #[cfg(test)]
    top_probe: usize,
    /// whether `top_probe` is checked against `work_total()` (true at depth 0) or epoch `work()`
    #[cfg(test)]
    top_probe_total: bool,
    /// branch/merge epoch tag validated against `SplitCand::epoch`
    #[cfg(test)]
    split_epoch: u32,
    /// epoch-local individual ID -> 0-based sorted rank in original genuine named individuals
    /// (`u32::MAX` for ineligible anonymous witnesses and generated hubs)
    #[cfg(test)]
    pub(super) const_rank: Box<[u32]>,
    /// sorted deduplicated epoch-local `(id_lo, id_hi)` pairs already decided unequal in `D`
    #[cfg(test)]
    pub(super) branch_neq: Box<[(u32, u32)]>,
    /// leaf lock protecting mutable `best` and immutable winning `winner`
    #[cfg(test)]
    pub(crate) split_slot: parking_lot::Mutex<SplitSlot>,
    /// atomic hints updated strictly while holding `split_slot`
    #[cfg(test)]
    pub(crate) has_split_cand: std::sync::atomic::AtomicBool,
    #[cfg(test)]
    pub(crate) best_split_prio: std::sync::atomic::AtomicU8,
    /// the repair's counts, for measurements: the notices of held triggers the root took,
    /// the markers it sent and the clauses it returned
    pub mcount: [AtomicUsize; 3],
    /// in a rooted run, whether the root derived the empty clause, which waits on the
    /// root's own list until its activation applies it. The root's flush clears it as it
    /// starts and ends at it, and the root derives nothing more while it is set, since the
    /// empty clause makes the root unsatisfiable and its other clauses moot (item 1260).
    /// Only the root's activation, which holds the root's lock, reads or writes it.
    pub(super) root_empty: std::sync::atomic::AtomicBool,
    /// Option 2 (`rawQ`) adaptive stopping / observe-only diagnostic state (`None` when off).
    adaptive: Option<Box<AdaptiveState>>,
    /// Carried cumulative read count across algebraic cardinality solves so repeated small
    /// solves bill whole conclusions (`WORK_READS` reads each) to the Tier D attempt meter.
    pub(super) card_reads: AtomicUsize,
    /// The reads of the guarded dispatch's lookups and merges that the activations left
    /// short of a conclusion, so that many short lookups charge whole conclusions
    /// ([`finish_guard_meter`], [`DlRun::fold_guard_reads`]).
    pub(super) guard_reads: AtomicUsize,
    /// The ledger of the guarded dispatch: the conclusions that its lookups and merges
    /// charged to the work bound for their reads. They are part of [`DlRun::work`], and
    /// the conclusions the run derived are the work less this count.
    guard_work: AtomicUsize,
    /// Disables cautious unrooted virtual universal-over-Skolem premises when
    /// `true` (used by tests to compare virtual vs eager parity and by
    /// `SPARKLES_DL_VIRT_UNIV=0`).
    pub(super) no_virt_univ: bool,
    /// Carried raw posting reads for virtual universal-over-Skolem scans so repeated short
    /// lookups bill whole conclusions (`WORK_READS` reads each) to the work bound.
    pub(super) virt_reads: AtomicUsize,
    /// Instrumentation counters for virtual universal-over-Skolem premises.
    pub(super) virt_stats: VirtUnivStats,
}

/// Atomic instrumentation counters for cautious virtual universal-over-Skolem premises.
#[derive(Default)]
pub struct VirtUnivStats {
    /// Eligible universal holder registrations kept factored.
    pub deferred_holders: AtomicUsize,
    /// Eligible role edge registrations kept factored.
    pub deferred_edges: AtomicUsize,
    /// Distinct `(target, atom)` `Hyp` markers sent via virtual universal propagation.
    pub hyp_markers: AtomicUsize,
    /// Virtual `(holder, role)` pairs materialized on demand for a `Pred` consumer.
    pub demanded_joins: AtomicUsize,
    /// `F(f, B)` conclusions materialized eagerly by universal propagation (fallback/non-eligible).
    pub materialized_f: AtomicUsize,
}

/// Snapshot of [`VirtUnivStats`].
#[cfg(test)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct VirtUnivSnapshot {
    pub deferred_holders: usize,
    pub deferred_edges: usize,
    pub hyp_markers: usize,
    pub demanded_joins: usize,
    pub materialized_f: usize,
}

#[cfg(test)]
thread_local! {
    static VIRT_UNIV_TEST: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

/// Runs `f` with cautious virtual universal-over-Skolem premises forced on or off on the
/// current thread, for exact virtual-vs-eager parity tests.
#[cfg(test)]
pub(crate) fn with_virt_univ<R>(on: bool, f: impl FnOnce() -> R) -> R {
    struct Reset(Option<bool>);
    impl Drop for Reset {
        fn drop(&mut self) {
            VIRT_UNIV_TEST.with(|c| c.set(self.0));
        }
    }
    let prev = VIRT_UNIV_TEST.with(|c| c.replace(Some(on)));
    let _reset = Reset(prev);
    f()
}

/// Whether cautious virtual universal-over-Skolem premises are enabled for new runs.
pub fn virt_univ_switch() -> bool {
    #[cfg(test)]
    if let Some(v) = VIRT_UNIV_TEST.with(|c| c.get()) {
        return v;
    }
    std::env::var_os("SPARKLES_DL_VIRT_UNIV").as_deref() != Some(std::ffi::OsStr::new("0"))
}

/// [`DlRun::mrepair`]: M-send and M-return are on.
pub const MREPAIR_ON: u8 = 1;
/// [`DlRun::mrepair`]: M-send also sends the marker to the holder itself, which holds it
/// already, so the marker is a tautology there.
pub const MREPAIR_HOLDER: u8 = 2;
/// [`DlRun::mrepair`]: M-send sends the marker of a trigger that is a live unit of the root
/// too, which the registered contexts take as the root's fact already.
pub const MREPAIR_UNITS: u8 = 4;
/// [`DlRun::mrepair`]: M-send sends the marker to every registered context, the wide arm,
/// and not only to those that the root reaches by successors, the pair set P_R of PLAN v3.1.
pub const MREPAIR_WIDE: u8 = 8;
/// [`DlRun::mrepair`], for the deficits' tests only: the root returns no clause (M-return),
/// so that a missing product shows in the diagnostic's second deficit.
pub const MREPAIR_NO_RETURN: u8 = 32;
/// [`DlRun::mrepair`], for the deficits' tests only: a context that the root registers or
/// reaches late takes no marker sent before, so that a missing marker shows in the first.
pub const MREPAIR_NO_REPLAY: u8 = 64;
/// [`DlRun::mrepair`]: M-return-cf. M-return resolves a returned clause only with premises
/// of the holder whose body has no ground literal (no `no_xy` literal over constants or
/// function terms of constants, while permitting `x`-only bodies), at both initial return
/// arrival and late-premise replay. A product with a ground body then never arises, which
/// would go back to the root and out again through each alternative condition of its body
/// atoms. The classifier uses this filter with [`MREPAIR_ON`] in a rooted run.
pub const MREPAIR_CF: u8 = 128;

impl DlRun {
    pub fn new(eager: bool, worked: std::sync::Arc<std::sync::atomic::AtomicBool>) -> DlRun {
        DlRun {
            eager,
            worked,
            shared_facts: shared_facts_switch(),
            forward_facts: forward_facts_switch(),
            skip_known_eq_atoms: false,
            eq_units: super::dl_eq::eq_units_switch(),
            rooted_subsumed: rooted_subsumed_switch(),
            weight_clause_heads: false,
            subsumption_blocks: std::env::var_os("SPARKLES_DL_SUBSUMPTION_BLOCKS").as_deref()
                != Some(std::ffi::OsStr::new("0")),
            full_eq_scan: !super::dl_eq::prescan_switch(),
            no_virt_univ: !virt_univ_switch(),
            ..DlRun::default()
        }
    }

    /// Snapshot of virtual universal-over-Skolem instrumentation counters.
    #[cfg(test)]
    pub fn virt_univ_stats(&self) -> VirtUnivSnapshot {
        VirtUnivSnapshot {
            deferred_holders: self.virt_stats.deferred_holders.load(Ordering::Relaxed),
            deferred_edges: self.virt_stats.deferred_edges.load(Ordering::Relaxed),
            hyp_markers: self.virt_stats.hyp_markers.load(Ordering::Relaxed),
            demanded_joins: self.virt_stats.demanded_joins.load(Ordering::Relaxed),
            materialized_f: self.virt_stats.materialized_f.load(Ordering::Relaxed),
        }
    }
    #[cfg(test)]
    pub(super) fn with_shared_facts(mut self, on: bool) -> DlRun {
        self.shared_facts = on;
        self
    }
    /// A run for the closure check of item 1229's lemma to replay Pred in, with copies of
    /// this run's clause table and interner at their ids and its settings, and with fresh
    /// counts, no bound on derived conclusions and no adaptive state. The check's
    /// derivations, the clauses it stores and the literals it interns then leave this run
    /// as the saturation left it, and a product past the width limit marks the copy.
    #[cfg(test)]
    pub(super) fn audit_copy(&self) -> DlRun {
        let empty = OnceLock::new();
        if let Some(&e) = self.empty.get() {
            let _ = empty.set(e);
        }
        DlRun {
            table: self.table.snapshot(),
            lits: self.lits.snapshot(),
            eager: self.eager,
            empty,
            width_limit: AtomicUsize::new(self.width_limit.load(Ordering::Relaxed)),
            mrepair: self.mrepair,
            shared_facts: self.shared_facts,
            forward_facts: self.forward_facts,
            eq_units: self.eq_units,
            rooted_subsumed: self.rooted_subsumed,
            weight_clause_heads: self.weight_clause_heads,
            subsumption_blocks: self.subsumption_blocks,
            full_eq_scan: self.full_eq_scan,
            merge: std::sync::atomic::AtomicBool::new(self.merge.load(Ordering::Relaxed)),
            merge_skip: self.merge_skip,
            split_mode: std::sync::atomic::AtomicU8::new(self.split_mode.load(Ordering::Relaxed)),
            split_probe: self.split_probe,
            top_probe: self.top_probe,
            top_probe_total: self.top_probe_total,
            split_epoch: self.split_epoch,
            const_rank: self.const_rank.clone(),
            branch_neq: self.branch_neq.clone(),
            ..DlRun::default()
        }
    }
    /// Whether a product too wide to make passed the run's bound.
    #[cfg(test)]
    pub(super) fn exhausted(&self) -> bool {
        self.exhausted.load(Ordering::Relaxed)
    }
    #[cfg(test)]
    pub(super) fn with_forward_facts(mut self, on: bool) -> DlRun {
        self.forward_facts = on;
        self
    }
    /// Whether a context other than the root forwards the root units it holds as the
    /// root's own messages, [`DlRun::forward_facts`] under [`DlRun::shared_facts`].
    pub(super) fn forwards_facts(&self) -> bool {
        self.shared_facts && self.forward_facts
    }
    #[cfg(test)]
    pub(super) fn split_meta_bytes(&self) -> usize {
        self.const_rank
            .len()
            .saturating_mul(std::mem::size_of::<u32>())
            .saturating_add(
                self.branch_neq
                    .len()
                    .saturating_mul(std::mem::size_of::<(u32, u32)>()),
            )
    }
    /// The bytes of the marker repair's table of the run's contexts, 0 without it. The
    /// contexts' own counts leave the table out, and so does [`DlRun::bytes`], as it leaves
    /// out the clause table's admitted bytes, so a recount of the contexts' bytes adds this.
    pub(super) fn mtab_bytes(&self) -> usize {
        self.mtab.get().map_or(0, |t| t.bytes())
    }
    pub(super) fn retained_metadata_bytes(&self) -> usize {
        let bytes = self.table.bytes() + self.lits.bytes();
        #[cfg(test)]
        let bytes = bytes + self.split_meta_bytes();
        bytes
    }

    pub fn bytes(&self) -> usize {
        let bytes = self.table.unadmitted_bytes()
            + self.lits.unadmitted_bytes()
            + self.stores.load(Ordering::Relaxed);
        #[cfg(test)]
        let bytes = bytes + self.split_meta_bytes();
        bytes
            + self
                .adaptive
                .as_ref()
                .map_or(0, |_| std::mem::size_of::<AdaptiveState>())
    }
    #[cfg(test)]
    #[inline]
    pub(super) fn merge_enabled(&self) -> bool {
        self.merge.load(Ordering::Relaxed)
    }
    #[cfg(test)]
    #[inline]
    pub(super) fn set_merge(&self, on: bool) {
        self.merge.store(on, Ordering::Relaxed);
    }
    #[cfg(test)]
    #[inline]
    pub(super) fn split_mode(&self) -> SplitMode {
        SplitMode::from_u8(self.split_mode.load(Ordering::Relaxed))
    }
    #[cfg(test)]
    #[inline]
    pub(super) fn set_split_mode(&self, mode: SplitMode) {
        self.split_mode.store(mode as u8, Ordering::Relaxed);
    }
    #[cfg(test)]
    #[inline]
    pub(super) fn split_epoch(&self) -> u32 {
        self.split_epoch
    }
    #[cfg(test)]
    #[inline]
    pub(super) fn split_probe(&self) -> usize {
        self.split_probe
    }
    /// Sets the universal-property fallback threshold for the current branch epoch.
    #[cfg(test)]
    pub(super) fn set_top_probe(&mut self, top_probe: usize, use_total: bool) {
        self.top_probe = top_probe;
        self.top_probe_total = use_total;
    }
    /// Whether the universal-property fallback threshold has been reached in this epoch.
    #[cfg(test)]
    #[inline]
    pub(super) fn top_probe_reached(&self) -> bool {
        let work = if self.top_probe_total {
            self.work_total()
        } else {
            self.work()
        };
        work >= self.top_probe
    }
    /// Configures item 1075 equality splitting metadata for a fresh rooted branch epoch.
    #[cfg(test)]
    pub(super) fn configure_split(
        &mut self,
        mode: SplitMode,
        probe: usize,
        epoch: u32,
        const_rank: Box<[u32]>,
        branch_neq: Box<[(u32, u32)]>,
    ) {
        *self.split_mode.get_mut() = mode as u8;
        self.split_probe = probe;
        self.top_probe = probe;
        self.top_probe_total = mode == SplitMode::TopOnProbe;
        self.split_epoch = epoch;
        self.const_rank = const_rank;
        self.branch_neq = branch_neq;
        *self.split_slot.get_mut() = SplitSlot::default();
        *self.has_split_cand.get_mut() = false;
        *self.best_split_prio.get_mut() = 0;
    }
    /// Records an eligible root disjunctive constant-equality candidate while no immutable
    /// winner has been published. Always populates `best` and both atomic hints regardless
    /// of current work count.
    #[cfg(test)]
    pub(crate) fn record_split_cand(&self, cand: SplitCand) {
        let mut slot = self.split_slot.lock();
        if slot.winner.is_some() {
            return;
        }
        if slot.best.is_none_or(|cur| cand.cmp_key() < cur.cmp_key()) {
            slot.best = Some(cand);
            self.has_split_cand.store(true, Ordering::Release);
            self.best_split_prio.store(cand.prio, Ordering::Release);
        }
    }
    /// Updates `slot.best` and both atomic hints together while the caller already holds
    /// `self.split_slot`.
    #[cfg(test)]
    pub(crate) fn refresh_split_best_locked(&self, slot: &mut SplitSlot, best: Option<SplitCand>) {
        slot.best = best;
        match best {
            Some(c) => {
                self.has_split_cand.store(true, Ordering::Release);
                self.best_split_prio.store(c.prio, Ordering::Release);
            }
            None => {
                self.has_split_cand.store(false, Ordering::Release);
                self.best_split_prio.store(0, Ordering::Release);
            }
        }
    }
    /// Takes the immutable winning split payload after all workers have joined.
    #[cfg(test)]
    pub(super) fn take_winning_split(&self) -> Option<SplitCand> {
        self.split_slot.lock().winner.take()
    }
    /// Fast lock-free check of whether a probe split checkpoint is due.
    #[cfg(test)]
    #[inline]
    pub(super) fn split_probe_reached(&self) -> bool {
        let mode = self.split_mode();
        if mode == SplitMode::Disabled {
            return false;
        }
        if mode.allows_top() && self.top_probe_reached() {
            return true;
        }
        if mode == SplitMode::TopOnProbe {
            return false;
        }
        if !self.has_split_cand.load(Ordering::Acquire) {
            return false;
        }
        (mode.eq_at_probe() && self.work() >= self.split_probe)
            || (mode.eager_pure() && self.best_split_prio.load(Ordering::Acquire) >= 2)
    }
    /// Total conclusions counted against this run's bound, including carried prefix work.
    #[cfg(test)]
    pub fn work_total(&self) -> usize {
        self.carried.saturating_add(self.work())
    }
    /// Current work bound, or 0 when unbounded.
    #[cfg(test)]
    pub fn work_limit(&self) -> usize {
        self.work_limit.load(Ordering::Relaxed)
    }
    /// Adds `n` prefix conclusions from earlier merge restarts without overwriting any
    /// carried history from reused contexts.
    #[cfg(test)]
    pub(super) fn add_carried(&mut self, n: usize) {
        self.carried = self.carried.saturating_add(n);
    }
    /// Stores the single harvested pair buffer after winning `STOP_MERGE`.
    #[cfg(test)]
    pub(super) fn set_merged(&self, pairs: Vec<(u32, u32)>, bytes: usize) {
        let mut slot = self.merged.lock();
        debug_assert!(
            slot.is_none(),
            "merge stop payload published more than once"
        );
        *slot = Some((pairs, bytes));
    }
    /// Takes the harvested pair buffer by move after workers join.
    #[cfg(test)]
    pub(super) fn take_merged(&self) -> Option<(Vec<(u32, u32)>, usize)> {
        self.merged.lock().take()
    }
    /// Starts another run over the table of the last one, whose kept contexts name its
    /// clauses by id (roadmap item 753). The bytes of the kept contexts' stores count
    /// with their states, so the run counts only what it adds, and it counts its own
    /// conclusions. Its bound on derived conclusions counts those of the runs before it
    /// too, back to the last that started again, which derived the kept contexts' (roadmap
    /// item 990), and a kept run past the bound starts again in full. The sum stands for
    /// what a run that starts again over the same axioms would derive, and the contexts
    /// of removed axioms still count in it, but it is not a bound on that: such a run
    /// derives its redundant conclusions in another order and can derive more, so a kept
    /// run can answer in full where a run that starts again falls back.
    pub fn begin_run(&mut self) {
        *self.stores.get_mut() = 0;
        self.table.sync_unadmitted_on_begin_run();
        self.lits.sync_unadmitted_on_begin_run();
        self.carried = self.carried.saturating_add(*self.work.get_mut());
        *self.work.get_mut() = 0;
        *self.work_limit.get_mut() = 0;
        *self.width_limit.get_mut() = 0;
        *self.exhausted.get_mut() = false;
        *self.root_empty.get_mut() = false;
        *self.card_reads.get_mut() = 0;
        *self.guard_reads.get_mut() = 0;
        *self.guard_work.get_mut() = 0;
        for c in &mut self.mcount {
            *c.get_mut() = 0;
        }
        self.adaptive = None;
        #[cfg(test)]
        {
            *self.merge.get_mut() = false;
            self.merge_skip = None;
            *self.merged.get_mut() = None;
            *self.split_mode.get_mut() = SplitMode::Disabled as u8;
            self.split_probe = 0;
            self.top_probe = 0;
            self.top_probe_total = false;
            self.split_epoch = 0;
            self.const_rank = Box::new([]);
            self.branch_neq = Box::new([]);
            *self.split_slot.get_mut() = SplitSlot::default();
            *self.has_split_cand.get_mut() = false;
            *self.best_split_prio.get_mut() = 0;
        }
    }
    /// Enables Option 2 (`rawQ`) adaptive tracking for this attempt. When `enforce` is
    /// `true`, also sets `work_limit = policy.ceiling` and arms the adaptive stop latch;
    /// when `enforce` is `false` (observe-only diagnostic mode), keeps the caller-selected
    /// fixed `work_limit` and leaves the stop latch untouched.
    pub(super) fn enable_adaptive(
        &mut self,
        policy: AdaptivePolicy,
        enforce: bool,
        diag: bool,
        meta: AdaptiveMeta,
    ) {
        #[cfg(test)]
        ADAPTIVE_ALLOC_COUNT_TEST.with(|c| c.set(c.get() + 1));
        self.adaptive = Some(Box::new(AdaptiveState::new(policy, enforce, diag, meta)));
        if enforce {
            self.set_work_limit(policy.ceiling);
        }
    }
    /// Stops adaptive sampling at the joined saturation boundary so post-saturation
    /// rounds (such as entangled individual marking) emit no late `ADAPTIVE-SAMPLE` rows
    /// and latch no post-saturation policy guards, without affecting fixed-limit or
    /// forced-exhaustion work enforcement.
    pub(super) fn stop_adaptive_sampling(&self) {
        if let Some(a) = self.adaptive.as_deref() {
            a.sampling_stopped.store(true, Ordering::Relaxed);
        }
    }
    /// Disarms adaptive work-bound enforcement once a non-work stop has already won on a
    /// `partial = true` run, keeping `AdaptiveState` allocated so `bytes()` accounting
    /// remains accurate through individual marking and partial result construction.
    /// Non-adaptive (`adaptive.is_none()`) and observe-only (`!a.enforce`) runs are
    /// completely unaffected and keep their verbatim fixed-limit, width-limit, and
    /// forced-exhaustion enforcement.
    pub(super) fn disarm_adaptive_work_bound(&self) {
        if let Some(a) = self.adaptive.as_deref()
            && a.enforce
        {
            a.sampling_stopped.store(true, Ordering::Relaxed);
            a.enforce_disarmed.store(true, Ordering::Relaxed);
        }
    }
    #[inline]
    pub(super) fn tracks_adaptive(&self) -> bool {
        self.adaptive.is_some()
    }
    #[inline]
    pub(super) fn is_adaptive_enforced(&self) -> bool {
        self.adaptive.as_deref().is_some_and(|a| a.enforce)
    }
    #[inline]
    pub(super) fn is_adaptive_diag(&self) -> bool {
        self.adaptive.as_deref().is_some_and(|a| a.diag)
    }
    pub(super) fn adaptive_meta(&self) -> Option<AdaptiveMeta> {
        self.adaptive.as_deref().map(|a| a.meta)
    }
    pub(super) fn root_work(&self) -> usize {
        self.adaptive
            .as_deref()
            .map_or(0, |a| a.root_work.load(Ordering::Relaxed))
    }
    pub(super) fn raw_queue(&self) -> usize {
        self.adaptive
            .as_deref()
            .map_or(0, |a| a.raw_queue.load(Ordering::Relaxed))
    }
    pub(super) fn raw_pushed(&self) -> usize {
        self.adaptive
            .as_deref()
            .map_or(0, |a| a.raw_pushed.load(Ordering::Relaxed))
    }
    pub(super) fn mrepair_work(&self) -> usize {
        self.adaptive
            .as_deref()
            .map_or(0, |a| a.mrepair_work.load(Ordering::Relaxed))
    }
    pub(super) fn stop_guard(&self) -> WorkStopGuard {
        self.adaptive.as_deref().map_or(WorkStopGuard::None, |a| {
            WorkStopGuard::from_u8(a.stop_guard.load(Ordering::Relaxed))
        })
    }
    pub(super) fn stop_requested_at(&self) -> usize {
        self.adaptive
            .as_deref()
            .map_or(0, |a| a.stop_requested_at.load(Ordering::Relaxed))
    }
    pub(super) fn hypothetical_guard(&self) -> WorkStopGuard {
        self.adaptive.as_deref().map_or(WorkStopGuard::None, |a| {
            WorkStopGuard::from_u8(a.hypothetical_guard.load(Ordering::Relaxed))
        })
    }
    pub(super) fn hypothetical_at(&self) -> usize {
        self.adaptive
            .as_deref()
            .map_or(0, |a| a.hypothetical_at.load(Ordering::Relaxed))
    }
    pub(super) fn adaptive_samples(&self) -> usize {
        self.adaptive
            .as_deref()
            .map_or(0, |a| a.samples.load(Ordering::Relaxed))
    }
    /// Counts `n` attempted root derivations in `dl_root::derive_covered`.
    #[inline]
    pub(super) fn count_root(&self, n: usize) {
        #[cfg(test)]
        if IN_TAUTOLOGY_SHADOW.with(std::cell::Cell::get) {
            return;
        }
        if let Some(a) = self.adaptive.as_deref() {
            a.root_work.fetch_add(n, Ordering::Relaxed);
        }
    }
    /// Counts `n` conclusions that the guarded dispatch charged for its reads, which the
    /// caller also counts as work.
    #[inline]
    pub(super) fn count_guard(&self, n: usize) {
        if n > 0 {
            self.guard_work.fetch_add(n, Ordering::Relaxed);
        }
    }
    /// Adds the reads that an activation's lookups left short of a conclusion to the
    /// run's, and charges a conclusion to the work bound and to the dispatch's ledger for
    /// every [`WORK_READS`] that the sum passes. The sum is the same on every schedule.
    pub(super) fn fold_guard_reads(&self, reads: usize) {
        if reads == 0 {
            return;
        }
        let prev = self.guard_reads.fetch_add(reads, Ordering::Relaxed);
        let billed = (prev.saturating_add(reads) / WORK_READS).saturating_sub(prev / WORK_READS);
        if billed > 0 {
            self.count_guard(billed);
            self.count(billed);
        }
    }
    /// The conclusions that the guarded dispatch charged for its reads so far.
    #[cfg(test)]
    pub(super) fn guard_work(&self) -> usize {
        self.guard_work.load(Ordering::Relaxed)
    }
    /// Counts `n` direct marker-repair work units when diagnostic mode is active.
    #[inline]
    pub(super) fn count_mrepair(&self, n: usize) {
        if n > 0
            && let Some(a) = self.adaptive.as_deref()
            && a.diag
        {
            a.mrepair_work.fetch_add(n, Ordering::Relaxed);
        }
    }
    /// Records one successful insertion into a participating store's processing heap.
    #[inline]
    pub(super) fn on_queue_push(&self) {
        if let Some(a) = self.adaptive.as_deref() {
            a.raw_pushed.fetch_add(1, Ordering::Relaxed);
            a.raw_queue.fetch_add(1, Ordering::Relaxed);
        }
    }
    /// Records `n` pops (dead or live) from a participating store's processing heap.
    #[inline]
    pub(super) fn on_queue_pop(&self, n: usize) {
        if n == 0 {
            return;
        }
        if let Some(a) = self.adaptive.as_deref() {
            let prev = a.raw_queue.fetch_sub(n, Ordering::Relaxed);
            assert!(
                prev >= n,
                "raw_queue underflow: attempted to pop {n} with raw_queue={prev}"
            );
        }
    }
    pub(super) fn grow(&self, bytes: usize) {
        self.stores.fetch_add(bytes, Ordering::Relaxed);
    }
    pub(super) fn shrink(&self, bytes: usize) {
        if bytes == 0 {
            return;
        }
        let _ = self
            .stores
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |m| {
                Some(m.saturating_sub(bytes))
            });
    }
    /// Bounds the conclusions the run derives, which bounds its time where redundant
    /// conclusions keep its memory flat.
    pub fn set_work_limit(&self, n: usize) {
        self.work_limit.store(n, Ordering::Relaxed);
    }
    /// Limits the choices of one product of the run, past which it passes its bound on
    /// derived conclusions (roadmap item 1011).
    pub fn set_width_limit(&self, n: usize) {
        self.width_limit.store(n, Ordering::Relaxed);
    }
    /// Whether a product of these lists has more choices than the run's limit.
    pub(super) fn too_wide(&self, lists: &[Vec<Side>]) -> bool {
        let l = self.width_limit.load(Ordering::Relaxed);
        l != 0
            && lists
                .iter()
                .try_fold(1usize, |n, x| n.checked_mul(x.len()).filter(|&n| n <= l))
                .is_none()
    }
    /// Whether the run has a bound on the conclusions it derives.
    pub fn bounded(&self) -> bool {
        self.work_limit.load(Ordering::Relaxed) != 0
    }
    /// Counts `n` derived conclusions.
    pub(super) fn count(&self, n: usize) -> bool {
        if let Some(limit) = self.speculative_allowance {
            let Ok(old) = self
                .work
                .try_update(Ordering::Relaxed, Ordering::Relaxed, |w| {
                    w.checked_add(n).filter(|&total| total <= limit)
                })
            else {
                self.exhaust_with(WorkStopGuard::TotalLimit);
                return false;
            };
            if let Some(a) = self.adaptive.as_deref()
                && n != 0
                && !a.sampling_stopped.load(Ordering::Relaxed)
            {
                self.sample_count(a, old, old + n);
            }
            return true;
        }
        let Some(a) = self.adaptive.as_deref() else {
            self.work.fetch_add(n, Ordering::Relaxed);
            return true;
        };
        self.count_adaptive(a, n);
        true
    }
    #[inline]
    fn count_adaptive(&self, a: &AdaptiveState, n: usize) {
        if n == 0 {
            return;
        }
        if a.sampling_stopped.load(Ordering::Relaxed) {
            self.work.fetch_add(n, Ordering::Relaxed);
            return;
        }
        let old = self
            .work
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |w| {
                Some(w.saturating_add(n))
            })
            .unwrap_or(usize::MAX);
        self.sample_count(a, old, old.saturating_add(n));
    }
    #[inline]
    fn sample_count(&self, a: &AdaptiveState, old: usize, new: usize) {
        let old_total = self.carried.saturating_add(old);
        let new_total = self.carried.saturating_add(new);
        let crossed = (old_total >> a.policy.sample_shift) != (new_total >> a.policy.sample_shift);
        if crossed {
            self.evaluate_adaptive_sample(a, new_total);
        } else if new_total > a.policy.ceiling {
            a.latch_policy_guard(WorkStopGuard::TotalLimit, new_total);
        }
    }
    #[cold]
    #[inline(never)]
    fn evaluate_adaptive_sample(&self, a: &AdaptiveState, work: usize) {
        a.samples.fetch_add(1, Ordering::Relaxed);
        if a.enforce && !a.diag && a.stop_guard.load(Ordering::Relaxed) != WorkStopGuard::None as u8
        {
            return;
        }
        let root_work = a.root_work.load(Ordering::Relaxed);
        let raw_q = a.raw_queue.load(Ordering::Relaxed);
        let raw_p = a.raw_pushed.load(Ordering::Relaxed);
        assert!(
            raw_q <= raw_p,
            "raw_queue ({raw_q}) exceeded raw_pushed ({raw_p})"
        );
        let p = &a.policy;
        // Declared simultaneous-crossing priority: total, root, absolute queue, ratio.
        let guard = if work > p.ceiling {
            WorkStopGuard::TotalLimit
        } else if root_work > p.root_limit {
            WorkStopGuard::RootWork
        } else if work >= p.warmup_work {
            if raw_q > p.queue_max {
                WorkStopGuard::QueueAbs
            } else if raw_p > 0
                && (raw_q as u128) * (p.ratio_den as u128) > (raw_p as u128) * (p.ratio_num as u128)
            {
                WorkStopGuard::QueueRatio
            } else {
                WorkStopGuard::None
            }
        } else {
            WorkStopGuard::None
        };
        if guard != WorkStopGuard::None {
            a.latch_policy_guard(guard, work);
        }
        #[cfg(test)]
        ON_ADAPTIVE_SAMPLE_TEST.with(|c| {
            if let Some(f) = c.borrow().as_ref() {
                f(work, guard);
            }
        });
        if a.diag {
            let first = if a.enforce {
                WorkStopGuard::from_u8(a.stop_guard.load(Ordering::Relaxed))
            } else {
                WorkStopGuard::from_u8(a.hypothetical_guard.load(Ordering::Relaxed))
            };
            let mw = a.mrepair_work.load(Ordering::Relaxed);
            eprintln!(
                "ADAPTIVE-SAMPLE run={} attempt={} mode={} policy={} cap={} after_counting={} mrepair={} threads={} work={} root_work={} raw_q={} raw_p={} mrepair_work={} trigger={} first={}",
                a.meta.run_id,
                a.meta.attempt,
                if a.enforce { "enforce" } else { "observe" },
                a.meta.policy_name,
                a.meta.effective_cap,
                usize::from(a.meta.after_counting),
                a.meta.mrepair,
                a.meta.threads,
                work,
                root_work,
                raw_q,
                raw_p,
                mw,
                guard.as_str(),
                first.as_str(),
            );
        }
    }
    /// Whether `n` conclusions alone, with those of the runs whose contexts this one
    /// keeps, are more than the run's bound, and marks the run past its bound when they
    /// are.
    pub(super) fn past(&self, n: usize) -> bool {
        if self
            .adaptive
            .as_deref()
            .is_some_and(|a| a.enforce && a.enforce_disarmed.load(Ordering::Relaxed))
        {
            return false;
        }
        let l = self.work_limit.load(Ordering::Relaxed);
        let past = l != 0 && self.carried.saturating_add(n) > l;
        if past {
            self.exhaust_with(WorkStopGuard::TotalLimit);
        }
        past
    }
    /// The conclusions derived so far.
    pub fn work(&self) -> usize {
        self.work.load(Ordering::Relaxed)
    }
    /// Passes the bound on derived conclusions at once, recording `guard` when adaptive
    /// enforcement is active.
    fn exhaust_with(&self, guard: WorkStopGuard) {
        if let Some(a) = self.adaptive.as_deref()
            && a.enforce
        {
            if a.enforce_disarmed.load(Ordering::Relaxed) {
                return;
            }
            let w = self
                .carried
                .saturating_add(self.work.load(Ordering::Relaxed));
            a.latch_stop(guard, w);
        }
        self.exhausted.store(true, Ordering::Relaxed);
    }
    /// Passes the bound on derived conclusions at once, for an inference too wide to make.
    /// The mark stays, where a sum would wrap once four inferences added a quarter of
    /// the range each before a check read it, and the run would then end as complete
    /// without them.
    #[cfg(test)]
    pub(super) fn exhaust(&self) {
        self.exhaust_with(WorkStopGuard::ForcedExhaust);
    }
    #[inline]
    fn over_work_adaptive(&self, a: &AdaptiveState) -> bool {
        if self.exhausted.load(Ordering::Relaxed) {
            let w = self
                .carried
                .saturating_add(self.work.load(Ordering::Relaxed));
            a.latch_stop(WorkStopGuard::ForcedExhaust, w);
            self.worked.store(true, Ordering::Relaxed);
            return true;
        }
        if a.stop_guard.load(Ordering::Relaxed) != WorkStopGuard::None as u8 {
            self.worked.store(true, Ordering::Relaxed);
            return true;
        }
        let l = self.work_limit.load(Ordering::Relaxed);
        let w = self
            .carried
            .saturating_add(self.work.load(Ordering::Relaxed));
        let over = l != 0 && w > l;
        if over {
            a.latch_stop(WorkStopGuard::TotalLimit, w);
            self.worked.store(true, Ordering::Relaxed);
        }
        over
    }
    /// Whether the run derived more conclusions than its bound, with those of the runs
    /// whose contexts it keeps, or left out an inference too wide to make, which passes
    /// the bound even when the run has none, since the run is incomplete without it.
    pub fn over_work(&self) -> bool {
        if let Some(a) = self.adaptive.as_deref()
            && a.enforce
        {
            if a.enforce_disarmed.load(Ordering::Relaxed) {
                return false;
            }
            return self.over_work_adaptive(a);
        }
        let l = self.work_limit.load(Ordering::Relaxed);
        let over = self.exhausted.load(Ordering::Relaxed)
            || l != 0
                && self
                    .carried
                    .saturating_add(self.work.load(Ordering::Relaxed))
                    > l;
        if over {
            self.worked.store(true, Ordering::Relaxed);
        }
        over
    }
    #[cfg(test)]
    pub(super) fn empty(&self) -> u32 {
        *self
            .empty
            .get_or_init(|| self.table.push(Clause::new(Vec::new(), Vec::new())))
    }

    /// Returns the table ID of the empty clause, pre-admitting its table entry and any
    /// new segment against `out` on first use.
    pub(super) fn empty_admitted<S: Sink>(out: &mut S) -> Option<u32> {
        if let Some(&id) = out.dl().empty.get() {
            return Some(id);
        }
        let id =
            super::dl_clause::push_clause_admitted(out, std::mem::size_of::<Clause>(), || {
                Clause::new(Vec::new(), Vec::new())
            })?;
        Some(*out.dl().empty.get_or_init(|| id))
    }
}

/// What a context keeps for Tier D.
#[derive(Default, Clone)]
pub struct DlSt {
    pub store: Store,
    /// in a rooted run, whether the context is a hypothetical successor, whose core is
    /// empty, so that its clauses hold of every element under no assumption
    pub empty_core: bool,
    /// in a rooted run, whether the context is taking a fact of the root, which it keeps
    pub taking_fact: bool,
    /// in a rooted run that forwards root units, the root's table id of the fact the
    /// context is taking, which its stored copy goes to predecessors by (item 1061)
    pub taking_root_id: Option<u32>,
    /// in a rooted run, whether the clause currently being processed by [`process`] is an
    /// exact empty-body unit delivered from the root (`Stored::fact == true`), cleared on
    /// every exit from `process`
    pub given_fact: bool,
    /// carried remainder `< WORK_READS` of the reads of a run that counts which derive
    /// nothing by themselves, the clause-blocker scans (item 896, R1a) and Pred's scans
    /// of the restrictions that reach a successor (item 1396), so that repeated short
    /// scans still accrue global work
    scan_reads: u8,
    /// in a rooted run with row 1231's marker repair, one more than the index of the
    /// context's slot in the run's [`MTab`](super::dl_root::MTab), 0 for none, which the
    /// padding after the flags above holds on a 64-bit target (item 1247). A clone of the context copies the
    /// slot's index and so names the same slot, which two contexts that run the repair must
    /// never do. Only the EL and Horn worlds clone a context's state, and a world applies no
    /// Tier D rule to its copy, so a copied slot is never taken or read.
    pub(super) mslot: u32,
    /// in a rooted run, the heads of the facts a hypothetical successor sent the root
    pub(super) promoted: FxHashSet<Box<[Lit]>>,
    /// the clauses over the predecessor that successors sent, by successor
    pub pred_in: FxHashMap<Ex, Vec<u32>>,
    pub(super) pred_seen: FxHashSet<(Ex, u32)>,
    /// the predecessors that registered, with the existential restriction they reach this
    /// context by
    pub dpreds: Vec<(Ex, Ex)>,
    /// the successors this context registered with, by existential restriction: the
    /// hypothetical successor, or under the eager strategy the context of what holds of
    /// the successor for certain. Kept sorted by `(target, ex_id)` with no duplicates so
    /// [`Self::edges_to`] slices a successor's explicit edges in O(log E) without scanning.
    edges: Vec<(Ex, Ex)>,
    /// the markers this context holds
    hyps: FxHashSet<Ex>,
    /// the markers sent, by target
    sent: FxHashSet<(Ex, Ex)>,
    /// the table ids of the clauses `s(y, x) → c(y)` of the propagations, which the
    /// registered predecessors take
    props: FxHashMap<(Role, Ex), u32>,
    /// in a test context, the named classes that do not hold, sorted
    pub neg: Vec<Ex>,
    /// in the root of a rooted run, its indexes by constant
    pub root: Option<Box<super::dl_root::RootSt>>,
    /// with the order between number restrictions, the names of the minimums that hold
    /// and wait for the context's units before they make their witnesses, since a minimum
    /// that entails one of them makes its own; [`flush`] releases them
    pending: Vec<Ex>,
    /// cautious unrooted virtual universal-over-Skolem state, allocated lazily
    /// on first virtual holder, edge, or `Pred` demand
    virt: Option<Box<VirtUniv>>,
}

// Item 1247: on a 64-bit target the repair's slot shares one aligned 8-byte word with the
// four flags before it, and every other field of `DlSt` is a whole number of such words,
// so the struct is exactly its fields with no other padding. Without the slot the flags
// would still take the word, padded, so the slot adds nothing to a context.
#[cfg(target_pointer_width = "64")]
const _: () = {
    use std::mem::{align_of, offset_of, size_of};
    assert!(align_of::<DlSt>() == 8);
    let slot = offset_of!(DlSt, mslot);
    let word = slot - slot % 8;
    assert!(slot + size_of::<u32>() <= word + 8);
    let flags = [
        offset_of!(DlSt, empty_core),
        offset_of!(DlSt, taking_fact),
        offset_of!(DlSt, given_fact),
        offset_of!(DlSt, scan_reads),
    ];
    let mut i = 0;
    while i < flags.len() {
        assert!(flags[i] >= word && flags[i] < word + 8);
        i += 1;
    }
    assert!(
        size_of::<DlSt>()
            == size_of::<Store>()
                + 8
                + size_of::<Option<u32>>()
                + size_of::<FxHashSet<Box<[Lit]>>>()
                + size_of::<FxHashMap<Ex, Vec<u32>>>()
                + size_of::<FxHashSet<(Ex, u32)>>()
                + 2 * size_of::<Vec<(Ex, Ex)>>()
                + size_of::<FxHashSet<Ex>>()
                + size_of::<FxHashSet<(Ex, Ex)>>()
                + size_of::<FxHashMap<(Role, Ex), u32>>()
                + 2 * size_of::<Vec<Ex>>()
                + size_of::<Option<Box<super::dl_root::RootSt>>>()
                + size_of::<Option<Box<VirtUniv>>>()
    );
};

impl DlSt {
    /// The carried remainder of the charged reads, for tests in other modules.
    #[cfg(test)]
    pub(super) fn scan_reads(&self) -> u8 {
        self.scan_reads
    }

    #[cfg(test)]
    pub fn bytes(&self) -> usize {
        self.bytes_poll(&mut |_| Ok::<(), std::convert::Infallible>(()))
            .unwrap_or_else(|e| match e {})
    }

    /// Retained heap and inline bytes of `self`, ticking `tick` across predecessor,
    /// promoted-head, and rooted-state tables.
    pub fn bytes_poll<E>(&self, tick: &mut impl FnMut(usize) -> Result<(), E>) -> Result<usize, E> {
        let mut total = std::mem::size_of::<DlSt>()
            + self.store.bytes()
            + map_vec_bytes_poll(&self.pred_in, tick)?
            + hash_table_bytes(self.pred_seen.capacity(), std::mem::size_of::<(Ex, u32)>())
            + self.dpreds.capacity() * std::mem::size_of::<(Ex, Ex)>()
            + self.edges.capacity() * std::mem::size_of::<(Ex, Ex)>()
            + hash_table_bytes(self.hyps.capacity(), std::mem::size_of::<Ex>())
            + hash_table_bytes(self.sent.capacity(), std::mem::size_of::<(Ex, Ex)>())
            + hash_table_bytes(
                self.props.capacity(),
                std::mem::size_of::<((Role, Ex), u32)>(),
            )
            + hash_table_bytes(self.promoted.capacity(), std::mem::size_of::<Box<[Lit]>>())
            + self.neg.capacity() * std::mem::size_of::<Ex>()
            + self.pending.capacity() * std::mem::size_of::<Ex>();
        for h in &self.promoted {
            tick(1)?;
            total += h.len() * std::mem::size_of::<Lit>();
        }
        if let Some(r) = &self.root {
            total += r.bytes_poll(tick)?;
        }
        if let Some(v) = &self.virt {
            total += v.bytes_poll(tick)?;
        }
        Ok(total)
    }

    /// Whether the context has no clause waiting for the rules, no minimum waiting to
    /// make its witnesses, and no pending virtual universal-over-Skolem replay.
    pub fn is_idle(&self) -> bool {
        self.store.is_idle()
            && self.pending.is_empty()
            && self.virt.as_deref().is_none_or(VirtUniv::is_idle)
    }

    /// Whether the context holds the marker of `a`.
    pub fn has_hyp(&self, a: Ex) -> bool {
        self.hyps.contains(&a)
    }

    /// All explicit `(ex_id, target)` edges registered by this context, sorted by
    /// `(target, ex_id)` with no duplicates.
    #[inline]
    pub(super) fn edges(&self) -> &[(Ex, Ex)] {
        &self.edges
    }

    /// The contiguous slice of explicit `(ex_id, v)` edges reaching successor `v`, sorted
    /// in strictly ascending order of restriction id `ex_id`.
    #[inline]
    pub(super) fn edges_to(&self, v: Ex) -> &[(Ex, Ex)] {
        let start = self.edges.partition_point(|&(_, w)| w < v);
        let end = start + self.edges[start..].partition_point(|&(_, w)| w == v);
        &self.edges[start..end]
    }

    /// Returns the registered successor of existential restriction `e`, if any.
    #[inline]
    pub(super) fn edge_target(&self, e: Ex) -> Option<Ex> {
        self.edges.iter().find(|&&(f, _)| f == e).map(|&(_, w)| w)
    }

    /// Inserts `(e, v)` into `self.edges` in ascending `(v, e)` order (deduplicated),
    /// pre-admitting any vector growth against `out`.
    pub(super) fn insert_edge_admit<S: Sink>(&mut self, e: Ex, v: Ex, out: &mut S) -> bool {
        let pos = self.edges.partition_point(|&(pe, pw)| (pw, pe) < (v, e));
        if self.edges.get(pos) == Some(&(e, v)) {
            return true;
        }
        let Some(bound) = vec_grow_bound(&self.edges) else {
            out.speculative_overflow();
            return false;
        };
        if bound > 0 && !out.admit_dl(bound) {
            return false;
        }
        let before = self.edges.capacity();
        self.edges.insert(pos, (e, v));
        let delta = (self.edges.capacity() - before) * std::mem::size_of::<(Ex, Ex)>();
        if bound > 0 {
            out.commit_dl(bound, delta);
        }
        true
    }

    /// Test helper that inserts `(e, v)` while preserving the `(v, e)` sort invariant.
    #[cfg(test)]
    pub(super) fn insert_edge(&mut self, e: Ex, v: Ex) {
        let pos = self.edges.partition_point(|&(pe, pw)| (pw, pe) < (v, e));
        if self.edges.get(pos) != Some(&(e, v)) {
            self.edges.insert(pos, (e, v));
        }
    }

    /// Test wrapper around [`DlSt::names_changed_poll`] with a no-op poll callback.
    #[cfg(test)]
    pub fn names_changed(&self, changed: &[bool]) -> bool {
        let mut noop = |_| Ok(());
        self.names_changed_poll(changed, &mut noop)
            .expect("noop poll never fails")
    }

    /// Whether a marker, a denied test class, a registered existential restriction, or a
    /// stored clause of the context, dead or not, names an expression that `changed` marks,
    /// or one it does not cover (roadmap item 753), polling `tick` across markers, edges,
    /// and stored clauses. Every rule reads the index by the atoms and the successor terms
    /// of its premises, and a premise is a unit of the context, a marker or a clause its
    /// store took, so a context that names no marked expression here or among its units made
    /// no inference that the changed rules give or take. A clause the store subsumed on
    /// arrival was a premise of none. The equalities and the interned literals of runs that
    /// count or have a root are not read, and count as marked.
    pub(super) fn names_changed_poll(
        &self,
        changed: &[bool],
        tick: &mut dyn FnMut(usize) -> Result<(), super::Error>,
    ) -> Result<bool, super::Error> {
        let hit = |e: Ex| changed.get(e as usize).copied().unwrap_or(true);
        for &a in &self.hyps {
            tick(1)?;
            if hit(a) {
                return Ok(true);
            }
        }
        for &a in &self.neg {
            tick(1)?;
            if hit(a) {
                return Ok(true);
            }
        }
        for &(e, _) in &self.edges {
            tick(1)?;
            if hit(e) {
                return Ok(true);
            }
        }
        for &a in &self.pending {
            tick(1)?;
            if hit(a) {
                return Ok(true);
            }
        }
        if let Some(v) = self.virt.as_deref()
            && v.names_changed_poll(changed, tick)?
        {
            return Ok(true);
        }
        for s in &self.store.clauses {
            tick(1)?;
            for l in s.c.body().iter().chain(s.c.head()) {
                tick(1)?;
                let matched = match l.kind() {
                    X | Y => hit(l.atom()),
                    F => hit(l.fun()) || hit(l.atom()),
                    RL => hit(l.fun()),
                    RY => false,
                    EQ | NE => {
                        hit(l.fun())
                            || match l.term() {
                                Term::Fun(g) => hit(g),
                                Term::X | Term::Y => false,
                            }
                    }
                    _ => true,
                };
                if matched {
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }

    /// Cooperative polling removal of the contexts for which `gone` answers true from the
    /// predecessors that registered, which register again when a run saturates them again
    /// (roadmap item 753). On `Err`, the caller's dirty flag discards the kept state.
    pub fn drop_predecessors_poll<E>(
        &mut self,
        gone: impl Fn(Ex) -> bool,
        tick: &mut impl FnMut(usize) -> Result<(), E>,
    ) -> Result<(), E> {
        let mut write = 0usize;
        for read in 0..self.dpreds.len() {
            tick(1)?;
            let item = self.dpreds[read];
            if !gone(item.0) {
                if write != read {
                    self.dpreds[write] = item;
                }
                write += 1;
            }
        }
        self.dpreds.truncate(write);
        Ok(())
    }

    /// Peak temporary scratch bytes needed by [`DlSt::shift_contexts`] when shifting dynamic
    /// context ids from `from` upward. Each hash table is rebuilt sequentially with
    /// `with_capacity_and_hasher(old.len(), ..)` and drops its old table before the next
    /// table starts, so the peak overlap is the maximum single rebuilt table.
    pub fn shift_scratch(
        &self,
        from: Ex,
        tick: &mut dyn FnMut(usize) -> Result<(), super::Error>,
    ) -> Result<usize, super::Error> {
        let mut peak = 0usize;
        let mut has_pred_in = false;
        for &v in self.pred_in.keys() {
            tick(1)?;
            if v >= from {
                has_pred_in = true;
                break;
            }
        }
        if has_pred_in {
            peak = peak.max(hash_table_bytes(
                self.pred_in.len(),
                std::mem::size_of::<(Ex, Vec<u32>)>(),
            ));
        }
        let mut has_pred_seen = false;
        for &(v, _) in &self.pred_seen {
            tick(1)?;
            if v >= from {
                has_pred_seen = true;
                break;
            }
        }
        if has_pred_seen {
            peak = peak.max(hash_table_bytes(
                self.pred_seen.len(),
                std::mem::size_of::<(Ex, u32)>(),
            ));
        }
        let mut has_sent = false;
        for &(v, _) in &self.sent {
            tick(1)?;
            if v >= from {
                has_sent = true;
                break;
            }
        }
        if has_sent {
            peak = peak.max(hash_table_bytes(
                self.sent.len(),
                std::mem::size_of::<(Ex, Ex)>(),
            ));
        }
        if let Some(r) = self.root.as_deref() {
            let mut has_pending = false;
            for &v in r.pred_pending.keys() {
                tick(1)?;
                if v >= from {
                    has_pending = true;
                    break;
                }
            }
            if has_pending {
                peak = peak.max(hash_table_bytes(
                    r.pred_pending.len(),
                    std::mem::size_of::<(Ex, Vec<u32>)>(),
                ));
            }
        }
        if let Some(v) = self.virt.as_deref() {
            peak = peak.max(v.shift_scratch(from, tick)?);
        }
        Ok(peak)
    }

    /// Adds `delta` to every context id from `from` upward that the state names, as
    /// [`State::shift_contexts`] does for the rest of the state.
    pub fn shift_contexts(
        &mut self,
        from: Ex,
        delta: Ex,
        tick: &mut dyn FnMut(usize) -> Result<(), super::Error>,
    ) -> Result<(), super::Error> {
        let up = |e: Ex| if e >= from { e + delta } else { e };
        for (u, _) in &mut self.dpreds {
            *u = up(*u);
            tick(1)?;
        }
        for (_, v) in &mut self.edges {
            *v = up(*v);
            tick(1)?;
        }
        debug_assert!(
            self.edges
                .windows(2)
                .all(|w| (w[0].1, w[0].0) < (w[1].1, w[1].0))
        );
        let mut has_pred_in = false;
        for &v in self.pred_in.keys() {
            tick(1)?;
            if v >= from {
                has_pred_in = true;
                break;
            }
        }
        if has_pred_in {
            let old = std::mem::take(&mut self.pred_in);
            let mut next = FxHashMap::with_capacity_and_hasher(old.len(), Default::default());
            for (v, c) in old {
                next.insert(up(v), c);
                tick(1)?;
            }
            self.pred_in = next;
        }
        let mut has_pred_seen = false;
        for &(v, _) in &self.pred_seen {
            tick(1)?;
            if v >= from {
                has_pred_seen = true;
                break;
            }
        }
        if has_pred_seen {
            let old = std::mem::take(&mut self.pred_seen);
            let mut next = FxHashSet::with_capacity_and_hasher(old.len(), Default::default());
            for (v, c) in old {
                next.insert((up(v), c));
                tick(1)?;
            }
            self.pred_seen = next;
        }
        let mut has_sent = false;
        for &(v, _) in &self.sent {
            tick(1)?;
            if v >= from {
                has_sent = true;
                break;
            }
        }
        if has_sent {
            let old = std::mem::take(&mut self.sent);
            let mut next = FxHashSet::with_capacity_and_hasher(old.len(), Default::default());
            for (v, a) in old {
                next.insert((up(v), a));
                tick(1)?;
            }
            self.sent = next;
        }
        if let Some(r) = self.root.as_deref_mut() {
            let mut has_pending = false;
            for &v in r.pred_pending.keys() {
                tick(1)?;
                if v >= from {
                    has_pending = true;
                    break;
                }
            }
            if has_pending {
                let old = std::mem::take(&mut r.pred_pending);
                let mut next = FxHashMap::with_capacity_and_hasher(old.len(), Default::default());
                for (v, c) in old {
                    next.insert(up(v), c);
                    tick(1)?;
                }
                r.pred_pending = next;
            }
        }
        if let Some(v) = self.virt.as_deref_mut() {
            v.shift_contexts(from, delta, tick)?;
        }
        Ok(())
    }
}

/// Stable reference to an eligible single-head universal holder premise (`Δ = ∅`, `X`-only body).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum VirtHolderPrem {
    /// Unit universal `→ d(x)` (`Γ = ∅`).
    Unit,
    /// Processed clause ID in `Store::clauses` with head `[Lit::x(d)]` and `X`-only body.
    Clause(u32),
}

/// Stable reference to an eligible single-head role premise (`Λ = ∅`, `X`-only body).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum VirtRolePrem {
    /// Unit existential `→ f(x)` with role `r` (`Π = ∅`).
    Unit(Role),
    /// Processed clause ID in `Store::clauses` with head `[Lit::rl(f, s)]` and `X`-only body.
    Clause(u32, Role),
}

impl VirtRolePrem {
    #[inline]
    fn role(self) -> Role {
        match self {
            VirtRolePrem::Unit(r) | VirtRolePrem::Clause(_, r) => r,
        }
    }
}

/// Eligible universal holder premises indexed under `(role, filler)`.
#[derive(Clone, Default)]
struct VirtHolderList {
    unit: bool,
    clauses: Vec<u32>,
}

/// Ineligible universal holder (`B == BOTTOM`, `Δ ≠ ∅`, or non-`X` body) kept for eager
/// fallback whenever a new eligible role premise arrives later.
#[derive(Clone, Copy, Debug)]
struct IneligibleHolder {
    role: Role,
    filler: Ex,
    /// `None` for a unit holder (`B == BOTTOM`), `Some((clause_id, holder_atom))` for a stored clause.
    clause: Option<(u32, Ex)>,
}

/// Ineligible role clause (`Λ ≠ ∅` or non-`X` body) kept for eager fallback whenever a new
/// eligible universal holder arrives later.
#[derive(Clone, Copy, Debug)]
struct IneligibleRl {
    role: Role,
    fun: Ex,
    clause: u32,
}

/// Pending on-demand `Pred` replay woken by a late holder or late role premise.
#[derive(Clone, Copy, Debug)]
enum VirtReplay {
    /// A new universal holder `(role, atom)` arrived after `PredC` clauses from `target`
    /// already demanded `atom`. Resumes reaching edges from `next_f`.
    Holder {
        target: Ex,
        atom: Ex,
        role: Role,
        holder: VirtHolderPrem,
        demand_len: usize,
        next_f: Ex,
    },
    /// A new role premise `(fun, role)` reaching `target` arrived after `PredC` clauses from
    /// `target` already demanded `atom`. Resumes demanded `cid`s from `next_cid`.
    Edge {
        target: Ex,
        atom: Ex,
        fun: Ex,
        role: VirtRolePrem,
        demand_len: usize,
        next_cid: usize,
    },
}

/// Per-context factored index and demand-replay state for cautious unrooted virtual
/// universal-over-Skolem premises.
#[derive(Default, Clone)]
struct VirtUniv {
    /// Eligible universal holders keyed by `(role, filler)`.
    holders: FxHashMap<(Role, Ex), VirtHolderList>,
    /// Distinct fillers `B` that have at least one eligible holder for `role`.
    fillers_by_role: FxHashMap<Role, Vec<Ex>>,
    /// Distinct compatible successor targets `v` reachable by some edge of subrole `s ⊑ role`.
    targets_by_role: FxHashMap<Role, Vec<Ex>>,
    /// Deduplication set for `(role, target)` entries in `targets_by_role`.
    target_roles_seen: FxHashSet<(Role, Ex)>,
    /// Returned `PredC` clause IDs from `target` whose body contains `X(atom)`.
    demands: FxHashMap<(Ex, Ex), Vec<u32>>,
    /// Distinct targets `v` with at least one outstanding demand for `atom`.
    demanded_targets: FxHashMap<Ex, Vec<Ex>>,
    /// Distinct atoms `B` demanded by at least one returned `PredC` clause from `target`.
    demanded_atoms_by_target: FxHashMap<Ex, Vec<Ex>>,
    /// Pending on-demand `Pred` replays drained by [`flush`].
    replay_queue: Vec<VirtReplay>,
    /// Index of the next pending replay item in `replay_queue`.
    replay_head: usize,
    /// Ineligible universal holders (`B == BOTTOM`, `Δ ≠ ∅`, or non-`X` body) for eager fallback.
    ineligible_holders: Vec<IneligibleHolder>,
    /// Ineligible role clauses (`Λ ≠ ∅` or non-`X` body) for eager fallback.
    ineligible_rl: Vec<IneligibleRl>,
}

impl VirtUniv {
    #[inline]
    fn is_idle(&self) -> bool {
        self.replay_head >= self.replay_queue.len()
    }

    fn bytes_poll<E>(&self, tick: &mut impl FnMut(usize) -> Result<(), E>) -> Result<usize, E> {
        let mut total = std::mem::size_of::<VirtUniv>()
            + hash_table_bytes(
                self.holders.capacity(),
                std::mem::size_of::<((Role, Ex), VirtHolderList)>(),
            )
            + map_vec_bytes_poll(&self.fillers_by_role, tick)?
            + map_vec_bytes_poll(&self.targets_by_role, tick)?
            + hash_table_bytes(
                self.target_roles_seen.capacity(),
                std::mem::size_of::<(Role, Ex)>(),
            )
            + map_vec_bytes_poll(&self.demands, tick)?
            + map_vec_bytes_poll(&self.demanded_targets, tick)?
            + map_vec_bytes_poll(&self.demanded_atoms_by_target, tick)?
            + self.replay_queue.capacity() * std::mem::size_of::<VirtReplay>()
            + self.ineligible_holders.capacity() * std::mem::size_of::<IneligibleHolder>()
            + self.ineligible_rl.capacity() * std::mem::size_of::<IneligibleRl>();
        for h in self.holders.values() {
            tick(1)?;
            total += h.clauses.capacity() * std::mem::size_of::<u32>();
        }
        Ok(total)
    }

    fn names_changed_poll(
        &self,
        changed: &[bool],
        tick: &mut dyn FnMut(usize) -> Result<(), super::Error>,
    ) -> Result<bool, super::Error> {
        let hit = |e: Ex| changed.get(e as usize).copied().unwrap_or(true);
        for &(_, b) in self.holders.keys() {
            tick(1)?;
            if hit(b) {
                return Ok(true);
            }
        }
        for &(_, a) in self.demands.keys() {
            tick(1)?;
            if hit(a) {
                return Ok(true);
            }
        }
        for h in &self.ineligible_holders {
            tick(1)?;
            if hit(h.filler) {
                return Ok(true);
            }
            if let Some((_, d)) = h.clause
                && hit(d)
            {
                return Ok(true);
            }
        }
        for r in &self.ineligible_rl {
            tick(1)?;
            if hit(r.fun) {
                return Ok(true);
            }
        }
        for item in &self.replay_queue[self.replay_head..] {
            tick(1)?;
            match *item {
                VirtReplay::Holder { atom, .. } => {
                    if hit(atom) {
                        return Ok(true);
                    }
                }
                VirtReplay::Edge { atom, fun, .. } => {
                    if hit(atom) || hit(fun) {
                        return Ok(true);
                    }
                }
            }
        }
        Ok(false)
    }

    fn shift_scratch(
        &self,
        from: Ex,
        tick: &mut dyn FnMut(usize) -> Result<(), super::Error>,
    ) -> Result<usize, super::Error> {
        let mut peak = 0usize;
        let mut has_seen = false;
        for &(_, v) in &self.target_roles_seen {
            tick(1)?;
            if v >= from {
                has_seen = true;
                break;
            }
        }
        if has_seen {
            peak = peak.max(hash_table_bytes(
                self.target_roles_seen.len(),
                std::mem::size_of::<(Role, Ex)>(),
            ));
        }
        let mut has_demands = false;
        for &(v, _) in self.demands.keys() {
            tick(1)?;
            if v >= from {
                has_demands = true;
                break;
            }
        }
        if has_demands {
            peak = peak.max(hash_table_bytes(
                self.demands.len(),
                std::mem::size_of::<((Ex, Ex), Vec<u32>)>(),
            ));
        }
        let mut has_atoms = false;
        for &v in self.demanded_atoms_by_target.keys() {
            tick(1)?;
            if v >= from {
                has_atoms = true;
                break;
            }
        }
        if has_atoms {
            peak = peak.max(hash_table_bytes(
                self.demanded_atoms_by_target.len(),
                std::mem::size_of::<(Ex, Vec<Ex>)>(),
            ));
        }
        Ok(peak)
    }

    fn shift_contexts(
        &mut self,
        from: Ex,
        delta: Ex,
        tick: &mut dyn FnMut(usize) -> Result<(), super::Error>,
    ) -> Result<(), super::Error> {
        let up = |e: Ex| if e >= from { e + delta } else { e };
        for vs in self.targets_by_role.values_mut() {
            for v in vs {
                *v = up(*v);
                tick(1)?;
            }
        }
        let mut has_seen = false;
        for &(_, v) in &self.target_roles_seen {
            tick(1)?;
            if v >= from {
                has_seen = true;
                break;
            }
        }
        if has_seen {
            let old = std::mem::take(&mut self.target_roles_seen);
            let mut next = FxHashSet::with_capacity_and_hasher(old.len(), Default::default());
            for (r, v) in old {
                next.insert((r, up(v)));
                tick(1)?;
            }
            self.target_roles_seen = next;
        }
        let mut has_demands = false;
        for &(v, _) in self.demands.keys() {
            tick(1)?;
            if v >= from {
                has_demands = true;
                break;
            }
        }
        if has_demands {
            let old = std::mem::take(&mut self.demands);
            let mut next = FxHashMap::with_capacity_and_hasher(old.len(), Default::default());
            for ((v, a), cids) in old {
                next.insert((up(v), a), cids);
                tick(1)?;
            }
            self.demands = next;
        }
        for vs in self.demanded_targets.values_mut() {
            for v in vs {
                *v = up(*v);
                tick(1)?;
            }
        }
        let mut has_atoms = false;
        for &v in self.demanded_atoms_by_target.keys() {
            tick(1)?;
            if v >= from {
                has_atoms = true;
                break;
            }
        }
        if has_atoms {
            let old = std::mem::take(&mut self.demanded_atoms_by_target);
            let mut next = FxHashMap::with_capacity_and_hasher(old.len(), Default::default());
            for (v, atoms) in old {
                next.insert(up(v), atoms);
                tick(1)?;
            }
            self.demanded_atoms_by_target = next;
        }
        for item in &mut self.replay_queue[self.replay_head..] {
            tick(1)?;
            match item {
                VirtReplay::Holder { target, .. } | VirtReplay::Edge { target, .. } => {
                    *target = up(*target);
                }
            }
        }
        Ok(())
    }
}

/// The bit that marks the class a test context's core denies.
const NEG: Ex = 1 << 31;

/// Fallible budgeted variant of the between-rounds group-test context constructor.
/// Its core is `x` and the complements of sorted `bs`.
pub(super) fn test_admitted(
    d: &super::saturate::Dynamic,
    x: Ex,
    bs: &[Ex],
    budget: &mut impl DynamicBudget,
) -> Option<Ex> {
    if bs.len() < 16 {
        let mut stack = [0 as Ex; 16];
        stack[0] = x;
        for (i, &b) in bs.iter().enumerate() {
            stack[i + 1] = b | NEG;
        }
        return d.intern_with_budget(&stack[..1 + bs.len()], budget);
    }
    let mut core = Vec::with_capacity(1 + bs.len());
    core.push(x);
    core.extend(bs.iter().map(|&b| b | NEG));
    d.intern_with_budget(&core, budget)
}

/// Whether the run has made the test context of whether `x` is below one of `bs`.
pub fn has_test(d: &super::saturate::Dynamic, x: Ex, bs: &[Ex]) -> bool {
    let mut core = vec![x];
    core.extend(bs.iter().map(|&b| b | NEG));
    d.find(&core).is_some()
}

/// The class that a test context with the core `core` tests, or `None` when `core` has no
/// denied class (such as an eager conjunction context whose core holds only positive
/// expressions), polling `tick` across the core entries.
pub(super) fn tested_class_poll(
    core: &[Ex],
    tick: &mut dyn FnMut(usize) -> Result<(), super::Error>,
) -> Result<Option<Ex>, super::Error> {
    let mut has_neg = false;
    let mut first_pos = None;
    for &m in core {
        tick(1)?;
        if m & NEG != 0 {
            has_neg = true;
        } else if first_pos.is_none() {
            first_pos = Some(m);
        }
        if has_neg && first_pos.is_some() {
            return Ok(first_pos);
        }
    }
    Ok(if has_neg { first_pos } else { None })
}

/// Test wrapper around [`tested_class_poll`] with a no-op poll callback.
#[cfg(test)]
pub fn tested_class(core: &[Ex]) -> Option<Ex> {
    let mut noop = |_| Ok(());
    tested_class_poll(core, &mut noop).expect("noop poll never fails")
}

/// Whether any expression named by a dynamic context's `core` (positive or denied) is
/// marked in `changed`, or lies outside `changed` (roadmap item 753), polling `tick`
/// across the core entries.
pub(super) fn core_changed_poll(
    core: &[Ex],
    changed: &[bool],
    tick: &mut dyn FnMut(usize) -> Result<(), super::Error>,
) -> Result<bool, super::Error> {
    for &m in core {
        tick(1)?;
        if changed.get((m & !NEG) as usize).copied().unwrap_or(true) {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Test wrapper around [`core_changed_poll`] with a no-op poll callback.
#[cfg(test)]
pub(super) fn core_changed(core: &[Ex], changed: &[bool]) -> bool {
    let mut noop = |_| Ok(());
    core_changed_poll(core, changed, &mut noop).expect("noop poll never fails")
}

/// Starts a test context: its core, `owl:Thing` and the class it denies.
pub fn init_test<S: Sink>(st: &mut State, core: &[Ex], out: &mut S) {
    out.me(Concl::Sub(TOP));
    for &m in core {
        if m & NEG != 0 {
            let Some(x) = ds_admit(st, out) else {
                return;
            };
            if !vec_push_admit(&mut x.neg, m & !NEG, out) {
                mark_interrupted(st);
                return;
            }
        } else {
            out.me(Concl::Sub(m));
        }
    }
}

/// The candidate subsumers of the classes that Tier D tests: the named classes that the
/// canonical model of each root's context makes true and that are not among its
/// subsumers, nor tested before.
///
/// The root's context is saturated under a total order of atoms, so its clauses have a
/// canonical model, built as in the completeness proof of the calculus (JAIR 2018,
/// Appendix C): the clauses whose body is empty and whose maximal literal is an atom over
/// x, in the order of that literal, each make it true unless another of its literals
/// already is. That model is one of the ontology and the root's core, so a class it leaves
/// false is not a subsumer, and only the classes it makes true need a test.
pub fn candidates(
    ix: &Index,
    ctx: &super::saturate::Contexts,
    roots: &[Ex],
    tested: &FxHashSet<(Ex, Ex)>,
) -> Vec<(Ex, Ex)> {
    let mut out = Vec::new();
    let mut max = Vec::new();
    for &x in roots {
        let Some(c) = ctx.get(x as usize).and_then(|c| c.get()) else {
            continue;
        };
        let st = c.st.lock();
        if st.bottom {
            continue;
        }
        let Some(d) = dl(&st) else { continue };
        let mut cs: Vec<((u8, Ex), &Clause)> = Vec::new();
        for (clause_id, s) in d.store.clauses.iter().enumerate() {
            if d.store.is_dead(clause_id) || !s.c.body().is_empty() {
                continue;
            }
            s.c.maximal(ix, &mut max);
            if let [m] = max.as_slice()
                && m.kind() == X
            {
                cs.push((super::dl_clause::rank(ix, m.atom()), &s.c));
            }
        }
        cs.sort_by_key(|&(k, _)| k);
        let mut model: FxHashSet<Ex> = FxHashSet::default();
        let mut found: Vec<Ex> = Vec::new();
        for (k, c) in cs {
            let a = k.1;
            let holds = c.head().iter().any(|l| {
                l.kind() == X && (st.subs.contains(&l.atom()) || model.contains(&l.atom()))
            });
            if holds {
                continue;
            }
            model.insert(a);
            if a != x && matches!(ix.head(a).node, Node::Class(_)) && !tested.contains(&(x, a)) {
                found.push(a);
            }
        }
        found.sort_unstable();
        out.extend(found.into_iter().map(|b| (x, b)));
    }
    out
}

/// Whether `x` has an untested candidate subsumer in the canonical model of its
/// disjunctive clauses, admitting its scratch against `admit` before allocation.
/// Returns `true` (conservatively treating `x` as incomplete) if admission or allocation
/// fails.
pub(super) fn has_pending_candidate(
    ix: &Index,
    ctx: &super::saturate::Contexts,
    x: Ex,
    tested: &FxHashSet<(Ex, Ex)>,
    admit: &mut dyn FnMut(usize) -> bool,
) -> bool {
    let Some(c) = ctx.get(x as usize).and_then(|c| c.get()) else {
        return false;
    };
    let st = c.st.lock();
    if st.bottom {
        return false;
    }
    let Some(d) = dl(&st) else {
        return false;
    };
    let mut eligible = 0usize;
    let mut max_head = 0usize;
    for (clause_id, s) in d.store.clauses.iter().enumerate() {
        if !d.store.is_dead(clause_id) && s.c.body().is_empty() {
            eligible += 1;
            max_head = max_head.max(s.c.head().len());
        }
    }
    if eligible == 0 {
        return false;
    }
    let cs_bytes = eligible.checked_mul(std::mem::size_of::<((u8, Ex), &Clause)>());
    let max_bytes = max_head.checked_mul(std::mem::size_of::<Lit>());
    // Exact hashbrown allocation size for `FxHashSet<Ex>` reserving up to `eligible`
    // entries (including 8-bucket jump at 4 entries and the SIMD control trailer).
    let model_bytes =
        super::dl_clause::checked_hash_table_bytes(eligible, std::mem::size_of::<Ex>());
    let Some(scratch) = cs_bytes
        .and_then(|a| a.checked_add(max_bytes?))
        .and_then(|a| a.checked_add(model_bytes?))
    else {
        return true;
    };
    if !admit(scratch) {
        return true;
    }
    let mut max = Vec::new();
    if max.try_reserve_exact(max_head).is_err() {
        return true;
    }
    let mut cs: Vec<((u8, Ex), &Clause)> = Vec::new();
    if cs.try_reserve_exact(eligible).is_err() {
        return true;
    }
    for (clause_id, s) in d.store.clauses.iter().enumerate() {
        if d.store.is_dead(clause_id) || !s.c.body().is_empty() {
            continue;
        }
        s.c.maximal(ix, &mut max);
        if let [m] = max.as_slice()
            && m.kind() == X
        {
            cs.push((super::dl_clause::rank(ix, m.atom()), &s.c));
        }
    }
    // Allocation-free sort: every clause in `cs` has a single strictly maximal literal
    // `a = k.1`, so all other head literals have strictly smaller rank and equal-key
    // clauses share the same `a`, making tie order irrelevant to `model` and the result.
    cs.sort_unstable_by_key(|&(k, _)| k);
    let mut model: FxHashSet<Ex> = FxHashSet::default();
    if model.try_reserve(cs.len()).is_err() {
        return true;
    }
    for (k, c) in cs {
        let a = k.1;
        let holds = c
            .head()
            .iter()
            .any(|l| l.kind() == X && (st.subs.contains(&l.atom()) || model.contains(&l.atom())));
        if holds {
            continue;
        }
        model.insert(a);
        if a != x && matches!(ix.head(a).node, Node::Class(_)) && !tested.contains(&(x, a)) {
            return true;
        }
    }
    false
}

pub(super) fn ds(st: &mut State) -> &mut DlSt {
    st.extra().dl.get_or_insert_with(Box::default)
}

/// Marks `st` interrupted without allocating a `DlSt` if it does not yet have one, so a
/// partial answer never reports an interrupted context complete.
#[inline]
pub(super) fn mark_interrupted(st: &mut State) {
    st.interrupted = true;
    if let Some(x) = st.extra.as_mut().and_then(|x| x.dl.as_deref_mut()) {
        x.store.interrupted = true;
    }
}

/// Ensures `st` has its `Extra` and `DlSt`, pre-admitting any newly boxed structs against
/// `out` before allocation. Returns `None` when `out` refuses the allocation.
pub(super) fn ds_admit<'a, S: Sink>(st: &'a mut State, out: &mut S) -> Option<&'a mut DlSt> {
    if st.extra.is_some() && dl(st).is_some() {
        return Some(ds(st));
    }
    let mut need = 0usize;
    if st.extra.is_none() {
        need += std::mem::size_of::<super::saturate::Extra>();
    }
    if dl(st).is_none() {
        need += std::mem::size_of::<DlSt>();
    }
    if !out.admit_dl(need) {
        mark_interrupted(st);
        return None;
    }
    let x = ds(st);
    out.commit_dl(need, need);
    Some(x)
}

/// Pushes `v` to `list`, pre-admitting reallocation overlap against `out`.
pub(super) fn vec_push_admit<T, S: Sink>(list: &mut Vec<T>, v: T, out: &mut S) -> bool {
    let Some(bound) = vec_grow_bound(list) else {
        out.speculative_overflow();
        return false;
    };
    if bound > 0 && !out.admit_dl(bound) {
        return false;
    }
    let delta = vec_push_delta(list, v);
    if bound > 0 {
        out.commit_dl(bound, delta);
    }
    true
}

/// Inserts `v` into `set`, pre-admitting rehash overlap against `out`. Returns `Some(true)`
/// when inserted, `Some(false)` when already present, and `None` when refused.
pub(super) fn set_insert_admit<T: Eq + std::hash::Hash, S: Sink>(
    set: &mut FxHashSet<T>,
    v: T,
    out: &mut S,
) -> Option<bool> {
    if set.contains(&v) {
        return Some(false);
    }
    let Some(bound) = set_insert_bound(set, &v) else {
        out.speculative_overflow();
        return None;
    };
    if bound > 0 && !out.admit_dl(bound) {
        return None;
    }
    let delta = set_insert_delta(set, v).unwrap_or(0);
    if bound > 0 {
        out.commit_dl(bound, delta);
    }
    Some(true)
}

pub(super) fn dl(st: &State) -> Option<&DlSt> {
    st.extra.as_ref().and_then(|x| x.dl.as_deref())
}

#[inline]
pub(super) fn dix(ix: &Index) -> &DlIx {
    ix.dl.as_deref().expect("a run with Tier D")
}

/// The role of an existential restriction.
#[inline]
fn role_of(ix: &Index, e: Ex) -> Option<Role> {
    match ix.head(e).node {
        Node::Exist(r, _) => Some(r),
        _ => None,
    }
}

/// The registered unary atom for a role's diagonal, shared with its inverse. A qualified
/// role `S_B` of a run that counts the current element has the atom of `S(x, x) ∧ B(x)`.
pub(super) fn diagonal(ix: &Index, r: Role) -> Option<Ex> {
    let find = |r| {
        ix.selfs
            .binary_search_by_key(&r, |&(role, _)| role)
            .ok()
            .map(|i| ix.selfs[i].1)
    };
    find(r)
        .or_else(|| ix.roles.inv(r).and_then(find))
        .or_else(|| {
            let d = ix.dl.as_deref()?;
            if r >= d.base {
                d.self_of.get(&r).copied()
            } else {
                None
            }
        })
}

/// The at-most restrictions and lazy clauses whose role counts the current element
/// through the unary atom `a`, with the holder, the bound, the role and the lazy head.
fn self_rows<'a>(dx: &'a DlIx, a: Ex) -> impl Iterator<Item = (Holder<'a>, u32, Role, &'a [Ex])> {
    let start = dx.self_rows.partition_point(|&(b, _)| b < a);
    let lazy_start = dx.atmosts.len();
    dx.self_rows[start..]
        .iter()
        .take_while(move |&&(b, _)| b == a)
        .map(move |&(_, i)| {
            let i = i as usize;
            if i < lazy_start {
                let (m, n, q) = dx.atmosts[i];
                (Holder::Class(m), n, q, &[][..])
            } else {
                let (m, n, q, head) = &dx.lazy[i - lazy_start];
                (m.map_or(Holder::Unit, Holder::Class), *n, *q, &head[..])
            }
        })
}

/// A new premise of the unary atom `a(x)` that makes x its own neighbour by a counted role
/// (item 1450): each at-most restriction and lazy clause of that role takes x as a fixed
/// candidate. Each row it visits is a read of the activation's meter, so that many rows
/// of the atom whose holder has no premise here still meet a check of the bounds.
pub(super) fn at_most_self<S: Sink>(
    ix: &Index,
    st: &State,
    a: Ex,
    prem: &Side,
    found: &mut Found,
    guard: &mut Guard<'_, S>,
) -> bool {
    let dx = dix(ix);
    if dx.self_atoms.binary_search(&a).is_err() {
        return true;
    }
    let meter = Meter::checks();
    for (holder, n, q, head) in self_rows(dx, a) {
        if !meter.read(1, &*guard) {
            return false;
        }
        if !at_most(
            ix,
            st,
            n,
            q,
            holder,
            Some(AtMostFixed::Edge(RTerm::X, prem, None)),
            head,
            found,
            guard,
        ) {
            return false;
        }
    }
    true
}

/// Normalize diagonal role atoms before they enter the literal store.
pub(super) fn diagonal_literal(
    ix: &Index,
    literal: super::dl_clause::XLit,
) -> super::dl_clause::XLit {
    use super::dl_clause::XLit;
    if let XLit::Role(r, a, b) = literal
        && a == b
        && let Some(d) = diagonal(ix, r)
    {
        XLit::Atom(d, a)
    } else {
        literal
    }
}

/// A premise's side: its body, and its head without the literal resolved on.
pub(super) type Side = (Vec<Lit>, Vec<Lit>);

pub(super) fn side(c: &Clause, without: Lit) -> Side {
    let h_len = c.head().iter().filter(|&&l| l != without).count();
    let mut head = Vec::with_capacity(h_len);
    head.extend(c.head().iter().copied().filter(|&l| l != without));
    (c.body().to_vec(), head)
}

/// The premise of a unit.
#[inline]
pub(super) fn unit() -> Side {
    (Vec::new(), Vec::new())
}

/// Visits each live premise whose maximal literal is `a(x)` directly from the borrowed
/// store without allocating an intermediate `Vec<Side>`, stopping early when `f` returns
/// `false`. Passes `(body, head, without)`.
fn for_each_partner_x(
    st: &State,
    a: Ex,
    mut f: impl FnMut(&[Lit], &[Lit], Option<Lit>) -> bool,
) -> bool {
    if a == TOP || st.subs.contains(&a) {
        return f(&[], &[], None);
    }
    let Some(d) = dl(st) else {
        return true;
    };
    let lit = Lit::x(a);
    let allow_sel = sel_partners_x();
    for i in d.store.with_x(a) {
        let s = &d.store.clauses[i as usize];
        if (allow_sel || !s.sel) && !f(s.c.body(), s.c.head(), Some(lit)) {
            return false;
        }
    }
    true
}

/// [`for_each_partner_x`], with each entry of the store's index of `X(a)` a read of
/// `meter` before the entry is tested, so that entries of dead or selected clauses that it
/// passes over also meet a check of the bounds. False once a check stopped the meter or
/// `f` answered false. The visit `f` reads the partner's literals through the same meter.
fn for_each_partner_x_read<S: Sink + ?Sized>(
    st: &State,
    out: &S,
    meter: &Meter,
    a: Ex,
    mut f: impl FnMut(&[Lit], &[Lit], Option<Lit>) -> bool,
) -> bool {
    if a == TOP || st.subs.contains(&a) {
        return meter.read(1, out) && f(&[], &[], None);
    }
    let Some(d) = dl(st) else {
        return true;
    };
    let lit = Lit::x(a);
    let allow_sel = sel_partners_x();
    for &i in d.store.by_x.get(&a).into_iter().flatten() {
        if !meter.read(1, out) {
            return false;
        }
        let s = &d.store.clauses[i as usize];
        if !d.store.is_dead(i as usize)
            && (allow_sel || !s.sel)
            && !f(s.c.body(), s.c.head(), Some(lit))
        {
            return false;
        }
    }
    true
}

/// [`for_each_partner_x_read`], threading `guard` into `f` so callers can both meter partner
/// scans and admit conclusions without conflicting borrows.
fn for_each_partner_x_metered<S: Sink>(
    st: &State,
    guard: &mut Guard<'_, S>,
    meter: &Meter,
    a: Ex,
    mut f: impl FnMut(&[Lit], &[Lit], Option<Lit>, &mut Guard<'_, S>) -> bool,
) -> bool {
    if a == TOP || st.subs.contains(&a) {
        return meter.read(1, &*guard) && f(&[], &[], None, guard);
    }
    let Some(d) = dl(st) else {
        return true;
    };
    let lit = Lit::x(a);
    let allow_sel = sel_partners_x();
    for &i in d.store.by_x.get(&a).into_iter().flatten() {
        if !meter.read(1, &*guard) {
            return false;
        }
        let s = &d.store.clauses[i as usize];
        if !d.store.is_dead(i as usize)
            && (allow_sel || !s.sel)
            && !f(s.c.body(), s.c.head(), Some(lit), guard)
        {
            return false;
        }
    }
    true
}

/// Whether `Lit::x(a)` survives `derive`'s head filtering (not `BOTTOM`, not denied in a
/// test context, and not stripped by `dx.order` disjointness with an existing unit).
#[cfg(test)]
#[inline]
fn head_x_kept(ix: &Index, dx: &DlIx, st: &State, a: Ex) -> bool {
    a != BOTTOM
        && !dl(st).is_some_and(|x| x.neg.binary_search(&a).is_ok())
        && !(dx.order
            && ix
                .disjoint_of(ix.head(a))
                .iter()
                .any(|set| st.disj.get(set).is_some_and(|&m| m != a)))
}

/// Metered [`head_x_kept`], returning `None` if cooperative cancellation stops the scan.
#[inline]
fn head_x_kept_metered<S: Sink + ?Sized>(
    ix: &Index,
    dx: &DlIx,
    st: &State,
    a: Ex,
    meter: &Meter,
    out: &S,
) -> Option<bool> {
    if a == BOTTOM || dl(st).is_some_and(|x| x.neg.binary_search(&a).is_ok()) {
        return Some(false);
    }
    if !dx.order {
        return Some(true);
    }
    meter.scan(ix.disjoint_of(ix.head(a)), out, |set| {
        !st.disj.get(set).is_some_and(|&m| m != a)
    })
}

/// Whether `Lit::x(a)` is already satisfied in `st` so `derive` discards any clause
/// carrying it in its head (preserving test-context `x.neg` denials).
#[inline]
fn head_x_holds(st: &State, a: Ex) -> bool {
    (a == TOP || st.subs.contains(&a)) && !dl(st).is_some_and(|x| x.neg.binary_search(&a).is_ok())
}

/// Whether every literal of a live stored clause `(body, head)` survives `derive`'s
/// simplification unchanged, so any conclusion whose unsimplified body and head are
/// supersets of `(body, head)` (and carries no `dx.counting` `NE` rewrite) is guaranteed
/// to be discarded or subsumed by it.
#[cfg(test)]
#[inline]
fn premise_stable(ix: &Index, dx: &DlIx, st: &State, body: &[Lit], head: &[Lit]) -> bool {
    !body
        .iter()
        .any(|l| l.kind() == X && (l.atom() == TOP || st.subs.contains(&l.atom())))
        && !head.iter().any(|&l| {
            (dx.counting && matches!(l.kind(), EQ | NE))
                || (l.kind() == X && !head_x_kept(ix, dx, st, l.atom()))
        })
}

/// Metered [`premise_stable`], counting literal reads in `body`, `head`, and any `dx.order`
/// disjointness checks, and returning `None` if cooperative cancellation stops the scan.
#[inline]
fn premise_stable_metered<S: Sink + ?Sized>(
    ix: &Index,
    dx: &DlIx,
    st: &State,
    body: &[Lit],
    head: &[Lit],
    meter: &Meter,
    out: &S,
) -> Option<bool> {
    if !meter.scan(body, out, |l| {
        !(l.kind() == X && (l.atom() == TOP || st.subs.contains(&l.atom())))
    })? {
        return Some(false);
    }
    let mut stopped = false;
    let stable = meter.scan(head, out, |&l| {
        if dx.counting && matches!(l.kind(), EQ | NE) {
            return false;
        }
        if l.kind() == X {
            match head_x_kept_metered(ix, dx, st, l.atom(), meter, out) {
                Some(true) => {}
                Some(false) => return false,
                None => {
                    stopped = true;
                    return false;
                }
            }
        }
        true
    })?;
    if stopped { None } else { Some(stable) }
}

/// Whether the literal over `f_e(x)` holds: e is a unit, and the literal is a role above
/// e's or an atom of e's successor's core.
#[inline]
fn holds_succ(ix: &Index, dx: &DlIx, st: &State, l: Lit) -> bool {
    let e = l.fun();
    if !st.subs.contains(&e) {
        return false;
    }
    match l.kind() {
        RL => role_of(ix, e).is_some_and(|r| dx.sub(ix, r, l.atom())),
        F => dx.in_core(e, l.atom()),
        _ => false,
    }
}

/// Visits each live premise whose maximal literal is `l`, over `f(x)`, directly from the
/// borrowed store without allocating an intermediate `Vec<Side>`, stopping early when `cb`
/// returns `false`. Passes `(body, head, without)`.
fn for_each_partner_succ(
    ix: &Index,
    dx: &DlIx,
    st: &State,
    l: Lit,
    mut cb: impl FnMut(&[Lit], &[Lit], Option<Lit>) -> bool,
) -> bool {
    if holds_succ(ix, dx, st, l) {
        return cb(&[], &[], None);
    }
    let Some(d) = dl(st) else {
        return true;
    };
    for i in d.store.with_succ(l) {
        let cl = &d.store.clauses[i as usize].c;
        if !cb(cl.body(), cl.head(), Some(l)) {
            return false;
        }
    }
    true
}

/// Metered [`for_each_partner_succ`]: bills every raw posting in `by_succ`, any multi-maxima
/// scan, and any synthetic unit match to `meter` before filtering dead or non-matching
/// clauses. Returns `false` if `meter` stops or `cb` returns `false`.
fn for_each_partner_succ_metered<S: Sink + ?Sized>(
    ix: &Index,
    dx: &DlIx,
    st: &State,
    l: Lit,
    meter: &Meter,
    out: &S,
    mut cb: impl FnMut(&[Lit], &[Lit], Option<Lit>) -> bool,
) -> bool {
    if holds_succ(ix, dx, st, l) {
        return meter.read(1, out) && cb(&[], &[], None);
    }
    let Some(d) = dl(st) else {
        return true;
    };
    d.store.for_each_with_succ_metered(
        l,
        |n| meter.read(n, out),
        |i| {
            let cl = &d.store.clauses[i as usize].c;
            cb(cl.body(), cl.head(), Some(l))
        },
    )
}

/// Visits each live premise of `t(x, f(x))` directly from the borrowed store without
/// allocating an intermediate `Vec<Side>`, stopping early when `cb` returns `false`.
/// Passes `(body, head, without)`.
fn for_each_partner_rl(
    ix: &Index,
    dx: &DlIx,
    st: &State,
    f: Ex,
    t: Role,
    mut cb: impl FnMut(&[Lit], &[Lit], Option<Lit>) -> bool,
) -> bool {
    if st.subs.contains(&f) && role_of(ix, f).is_some_and(|r| dx.sub(ix, r, t)) {
        return cb(&[], &[], None);
    }
    let Some(d) = dl(st) else {
        return true;
    };
    for (i, l) in d.store.over(f) {
        if l.kind() == RL && dx.sub(ix, l.atom(), t) {
            let cl = &d.store.clauses[i as usize].c;
            if !cb(cl.body(), cl.head(), Some(l)) {
                return false;
            }
        }
    }
    true
}

/// Metered [`for_each_partner_rl`]: bills every raw posting in `by_f`, any multi-maxima scan,
/// and any synthetic unit match to `meter` before filtering dead clauses, non-role literals,
/// or unrelated roles. Returns `false` if `meter` stops or `cb` returns `false`.
fn for_each_partner_rl_metered<S: Sink + ?Sized>(
    ix: &Index,
    st: &State,
    f: Ex,
    t: Role,
    meter: &Meter,
    out: &S,
    mut cb: impl FnMut(&[Lit], &[Lit], Option<Lit>) -> bool,
) -> bool {
    let dx = dix(ix);
    if st.subs.contains(&f) && role_of(ix, f).is_some_and(|r| dx.sub(ix, r, t)) {
        return meter.read(1, out) && cb(&[], &[], None);
    }
    let Some(d) = dl(st) else {
        return true;
    };
    d.store.for_each_over_metered(
        f,
        |n| meter.read(n, out),
        |i, l| {
            if l.kind() == RL && dx.sub(ix, l.atom(), t) {
                let cl = &d.store.clauses[i as usize].c;
                cb(cl.body(), cl.head(), Some(l))
            } else {
                true
            }
        },
    )
}

/// The successor terms with a role below `t`, each with its premises: the unit existential
/// restrictions, and the stored clauses whose maximal literal is a role below t.
fn partners_rf(ix: &Index, st: &State, t: Role, allow_uncarried: bool) -> Vec<(Ex, Vec<Side>)> {
    let dx = dix(ix);
    let mut out: Vec<(Ex, Vec<Side>)> = Vec::new();
    if !allow_uncarried && (t < dx.base && !dx.reaches(t) && !dx.counting || !dx.carries(t)) {
        return out;
    }
    let mut units: Vec<Ex> = Vec::new();
    if t < dx.base {
        let below = dx.below.get(t as usize).map_or(&[][..], |v| v.as_slice());
        if below.len() <= st.subs.len() {
            units.extend(below.iter().copied().filter(|e| st.subs.contains(e)));
        } else {
            for &e in &st.subs {
                if let Some(r) = role_of(ix, e)
                    && ix.roles.sub(r, t)
                {
                    units.push(e);
                }
            }
            units.sort_unstable();
        }
        // a unit into a singleton has its constant in place of a successor term (item 822)
        units.retain(|&e| into_nominal(ix, e).is_none());
    }
    out.extend(units.iter().map(|&e| (e, vec![unit()])));
    if let Some(d) = dl(st) {
        let mut ids: Vec<u32> = Vec::new();
        for (&s, v) in &d.store.by_rl {
            if dx.sub(ix, s, t) {
                ids.extend(v.iter().copied().filter(|&i| !d.store.is_dead(i as usize)));
            }
        }
        // by successor term, then in the order the clauses came
        let mut by: Vec<(Ex, u32, Lit)> = ids
            .into_iter()
            .filter_map(|i| {
                let l = d.store.max_of(i, |l| l.kind() == RL)?;
                (units.binary_search(&l.fun()).is_err()).then_some((l.fun(), i, l))
            })
            .collect();
        by.sort_unstable();
        for (f, i, l) in by {
            let p = side(&d.store.clauses[i as usize].c, l);
            match out.last_mut() {
                Some((g, ps)) if *g == f => ps.push(p),
                _ => out.push((f, vec![p])),
            }
        }
        out.sort_by_key(|&(f, _)| f);
    }
    out
}

/// Streams every successor term `e` with a role below `t` and its borrowed premise
/// `(body, head, without)` directly to `cb` with zero intermediate heap allocation, billing
/// raw scans to `meter`. Returns `Ok(true)` if finished, `Ok(false)` if `cb` returned
/// `false`, or `Err(())` if `meter` stopped.
#[allow(clippy::too_many_arguments)]
fn for_each_partner_rf_metered<S: Sink>(
    ix: &Index,
    st: &State,
    t: Role,
    allow_uncarried: bool,
    meter: &Meter,
    out: &mut S,
    mut cb: impl FnMut(Ex, &[Lit], &[Lit], Option<Lit>, &mut S) -> bool,
) -> Result<bool, ()> {
    let dx = dix(ix);
    if !allow_uncarried && (t < dx.base && !dx.reaches(t) && !dx.counting || !dx.carries(t)) {
        return Ok(true);
    }
    let is_unit_below = |e: Ex| -> bool {
        t < dx.base
            && st.subs.contains(&e)
            && role_of(ix, e).is_some_and(|r| ix.roles.sub(r, t))
            && into_nominal(ix, e).is_none()
    };
    if t < dx.base {
        let below = dx.below.get(t as usize).map_or(&[][..], |v| v.as_slice());
        if below.len() <= st.subs.len() {
            for &e in below {
                if !meter.read_mut(1, out) {
                    return Err(());
                }
                if st.subs.contains(&e)
                    && into_nominal(ix, e).is_none()
                    && !cb(e, &[], &[], None, out)
                {
                    return Ok(false);
                }
            }
        } else {
            for &e in &st.subs {
                if !meter.read_mut(1, out) {
                    return Err(());
                }
                if role_of(ix, e).is_some_and(|r| ix.roles.sub(r, t))
                    && into_nominal(ix, e).is_none()
                    && !cb(e, &[], &[], None, out)
                {
                    return Ok(false);
                }
            }
        }
    }
    if let Some(d) = dl(st) {
        for (&s, v) in &d.store.by_rl {
            if !meter.read_mut(1, out) {
                return Err(());
            }
            if !dx.sub(ix, s, t) {
                continue;
            }
            for &i in v {
                if !meter.read_mut(1, out) {
                    return Err(());
                }
                if d.store.is_dead(i as usize) {
                    continue;
                }
                let Some(max_opt) = d.store.max_of_metered(
                    i,
                    |n| meter.read_mut(n, out),
                    |l| l.kind() == RL && l.atom() == s,
                ) else {
                    return Err(());
                };
                let Some(l) = max_opt else {
                    continue;
                };
                let f = l.fun();
                if is_unit_below(f) {
                    continue;
                }
                let cl = &d.store.clauses[i as usize].c;
                if !cb(f, cl.body(), cl.head(), Some(l), out) {
                    return Ok(false);
                }
            }
        }
    }
    Ok(true)
}

/// Whether cautious unrooted virtual universal-over-Skolem premises are active for this run.
/// Under `dx.counting`, only roles passing [`DlIx::virt_univ_role_safe`] (and their Skolem
/// functions) use virtual universals; counted/equality-participating roles stay eager.
#[inline]
fn virt_univ_enabled<S: Sink + ?Sized>(dx: &DlIx, out: &S) -> bool {
    !out.dl().no_virt_univ
        && !out.dl().eager
        && dx.root.is_none()
        && (!dx.counting || dx.has_virt_univ_safe_role())
}

/// Finishes a virtual-universal [`Meter`], carrying any remainder into [`DlRun::virt_reads`]
/// so repeated short scans bill whole conclusions (`WORK_READS` reads each) to the work bound.
fn finish_virt_meter<S: Sink>(meter: Meter, out: &mut S) -> bool {
    let carry = meter.unbilled.replace(0);
    if carry > 0 {
        let prev = out.dl().virt_reads.fetch_add(carry, Ordering::Relaxed);
        let billed = prev
            .saturating_add(carry)
            .checked_div(WORK_READS)
            .unwrap_or(0)
            .saturating_sub(prev / WORK_READS);
        if billed > 0 {
            out.worked(billed);
            return out.go_on();
        }
    }
    !meter.stopped() && !out.stopped()
}

/// Visits every reflexive-transitive superrole `t` of `s` (`roles.sub(s, t)`) once in
/// deterministic order (`s` first, then `roles.sup[s]` excluding `s`).
#[inline]
fn for_each_super_role(
    roles: &super::index::Roles,
    s: Role,
    mut cb: impl FnMut(Role) -> bool,
) -> bool {
    if !cb(s) {
        return false;
    }
    if let Some(sups) = roles.sup.get(s as usize) {
        for &t in sups {
            if t != s && !cb(t) {
                return false;
            }
        }
    }
    true
}

/// Ensures `st` has its `DlSt` and lazily boxed [`VirtUniv`], pre-admitting any newly boxed
/// allocation against `out`.
fn virt_admit<'a, S: Sink>(st: &'a mut State, out: &mut S) -> Option<&'a mut VirtUniv> {
    if dl(st).is_some_and(|x| x.virt.is_some()) {
        return ds(st).virt.as_deref_mut();
    }
    ds_admit(st, out)?;
    let need = std::mem::size_of::<VirtUniv>();
    if !out.admit_dl(need) {
        mark_interrupted(st);
        return None;
    }
    let x = ds(st);
    x.virt = Some(Box::default());
    out.commit_dl(need, need);
    x.virt.as_deref_mut()
}

/// Pushes `v` into `map.entry(k).or_default()`, pre-admitting table and vector growth.
fn map_vec_push_admit<K: Eq + Hash, T, S: Sink>(
    map: &mut FxHashMap<K, Vec<T>>,
    key: K,
    val: T,
    out: &mut S,
) -> bool {
    let Some(bound) = map_vec_push_bound(map, &key) else {
        out.speculative_overflow();
        return false;
    };
    if bound > 0 && !out.admit_dl(bound) {
        return false;
    }
    let delta = map_vec_push(map, key, val);
    if bound > 0 {
        out.commit_dl(bound, delta);
    }
    true
}

/// Inserts `(role, filler, prem)` into `vu.holders` (and `vu.fillers_by_role` when `(role,
/// filler)` is new), pre-admitting all growth against `out`.
/// Returns `None` on admission refusal, else `Some((is_new_key, is_new_prem))`.
fn virt_holder_insert_admit<S: Sink>(
    vu: &mut VirtUniv,
    role: Role,
    filler: Ex,
    prem: VirtHolderPrem,
    out: &mut S,
) -> Option<(bool, bool)> {
    let key = (role, filler);
    if let Some(hl) = vu.holders.get(&key) {
        match prem {
            VirtHolderPrem::Unit => {
                if hl.unit {
                    return Some((false, false));
                }
                vu.holders.get_mut(&key).unwrap().unit = true;
                return Some((false, true));
            }
            VirtHolderPrem::Clause(hid) => {
                if hl.unit || hl.clauses.last() == Some(&hid) {
                    return Some((false, false));
                }
                let Some(bound) = vec_grow_bound(&hl.clauses) else {
                    out.speculative_overflow();
                    return None;
                };
                if bound > 0 && !out.admit_dl(bound) {
                    return None;
                }
                let delta = vec_push_delta(&mut vu.holders.get_mut(&key).unwrap().clauses, hid);
                if bound > 0 {
                    out.commit_dl(bound, delta);
                }
                return Some((false, true));
            }
        }
    }
    let entry_sz = std::mem::size_of::<((Role, Ex), VirtHolderList)>();
    let map_grow = if vu.holders.len() >= vu.holders.capacity() {
        next_hash_table_bytes(vu.holders.capacity(), entry_sz)?
    } else {
        0
    };
    let clauses_grow = match prem {
        VirtHolderPrem::Unit => 0,
        VirtHolderPrem::Clause(_) => {
            next_vec_cap(0, std::mem::size_of::<u32>())?.checked_mul(std::mem::size_of::<u32>())?
        }
    };
    let fillers_grow = map_vec_push_bound(&vu.fillers_by_role, &role)?;
    let Some(bound) = map_grow
        .checked_add(clauses_grow)
        .and_then(|b| b.checked_add(fillers_grow))
    else {
        out.speculative_overflow();
        return None;
    };
    if bound > 0 && !out.admit_dl(bound) {
        return None;
    }
    let before_table = hash_table_bytes(vu.holders.capacity(), entry_sz);
    let mut hl = VirtHolderList::default();
    let mut delta = 0usize;
    match prem {
        VirtHolderPrem::Unit => hl.unit = true,
        VirtHolderPrem::Clause(hid) => {
            delta += vec_push_delta(&mut hl.clauses, hid);
        }
    }
    vu.holders.insert(key, hl);
    delta += hash_table_bytes(vu.holders.capacity(), entry_sz).saturating_sub(before_table);
    delta += map_vec_push(&mut vu.fillers_by_role, role, filler);
    if bound > 0 {
        out.commit_dl(bound, delta);
    }
    Some((true, true))
}

/// Sends `Hyp(a)` to `v` via [`send_hyp`], updating virtual-universal marker stats and
/// reporting `false` (marking `st` interrupted) if admission or bounds stop delivery.
fn send_hyp_virt<S: Sink>(ix: &Index, st: &mut State, v: Ex, a: Ex, out: &mut S) -> bool {
    if a == TOP || dl(st).is_some_and(|x| x.sent.contains(&(v, a))) {
        return true;
    }
    send_hyp(ix, st, v, a, out);
    if dl(st).is_some_and(|x| x.sent.contains(&(v, a))) {
        out.dl()
            .virt_stats
            .hyp_markers
            .fetch_add(1, Ordering::Relaxed);
    }
    if st.interrupted || dl(st).is_some_and(|x| x.store.interrupted) || out.stopped() {
        mark_interrupted(st);
        return false;
    }
    true
}

/// Records an ineligible universal holder (`B == BOTTOM`, `Δ ≠ ∅`, or non-`X` body) so
/// future eligible role premises still materialize their eager cross-product with it.
fn virt_record_ineligible_holder<S: Sink>(
    st: &mut State,
    role: Role,
    filler: Ex,
    clause: Option<(u32, Ex)>,
    out: &mut S,
) -> bool {
    let Some(vu) = virt_admit(st, out) else {
        return false;
    };
    if !vec_push_admit(
        &mut vu.ineligible_holders,
        IneligibleHolder {
            role,
            filler,
            clause,
        },
        out,
    ) {
        mark_interrupted(st);
        return false;
    }
    true
}

/// Streams eager fallback conclusions `F(e, filler)` for an ineligible universal holder
/// `(t, filler, prem)` over every live role premise below `t`, billing raw scans to the work
/// meter and admitting every conclusion via [`Found::push_admitted`] with zero intermediate
/// snapshot allocation.
#[allow(clippy::too_many_arguments)]
fn virt_materialize_ineligible_holder<S: Sink>(
    ix: &Index,
    st: &mut State,
    t: Role,
    filler: Ex,
    prem: &Side,
    found: &mut Found,
    guard: &mut Guard<'_, S>,
) -> bool {
    let meter = Meter::new(Bill::Work);
    let res = for_each_partner_rf_metered(
        ix,
        st,
        t,
        false,
        &meter,
        guard,
        |e, pb, ph, without, guard| {
            let add = Lit::f(e, filler);
            let Some(bytes) = side_parts_bytes(prem, pb, ph, without, Some(add)) else {
                guard.speculative_overflow();
                return false;
            };
            if !found.push_admitted(
                bytes,
                || merge_parts(prem, pb, ph, without, Some(add)),
                guard,
            ) {
                return false;
            }
            guard
                .dl()
                .virt_stats
                .materialized_f
                .fetch_add(1, Ordering::Relaxed);
            true
        },
    );
    match res {
        Ok(true) => {
            if !finish_virt_meter(meter, guard) {
                mark_interrupted(st);
                return false;
            }
            true
        }
        Ok(false) | Err(()) => {
            let _ = finish_virt_meter(meter, guard);
            mark_interrupted(st);
            false
        }
    }
}

/// Records an ineligible role clause (`Λ ≠ ∅` or non-`X` body) so future eligible universal
/// holders still materialize their eager cross-product with it.
fn virt_record_ineligible_rl<S: Sink>(
    st: &mut State,
    role: Role,
    fun: Ex,
    clause: u32,
    out: &mut S,
) -> bool {
    let Some(vu) = virt_admit(st, out) else {
        return false;
    };
    if !vec_push_admit(
        &mut vu.ineligible_rl,
        IneligibleRl { role, fun, clause },
        out,
    ) {
        mark_interrupted(st);
        return false;
    }
    true
}

/// Registers an eligible single-head universal holder `(t, b, prem)` in `VirtUniv`:
/// delivers `Hyp(b)` to compatible targets, wakes prior `Pred` demands for `b`, and
/// materializes eager fallback conclusions only against any ineligible `RL` clauses.
fn virt_on_holder<S: Sink>(
    ix: &Index,
    st: &mut State,
    t: Role,
    b: Ex,
    prem: VirtHolderPrem,
    found: &mut Found,
    guard: &mut Guard<'_, S>,
) -> bool {
    let Some(vu) = virt_admit(st, guard) else {
        return false;
    };
    let Some((is_new_key, is_new_prem)) = virt_holder_insert_admit(vu, t, b, prem, guard) else {
        mark_interrupted(st);
        return false;
    };
    if !is_new_prem {
        return true;
    }
    guard
        .dl()
        .virt_stats
        .deferred_holders
        .fetch_add(1, Ordering::Relaxed);
    let meter = Meter::new(Bill::Work);
    if is_new_key {
        let target_len = dl(st)
            .and_then(|x| x.virt.as_deref())
            .and_then(|v| v.targets_by_role.get(&t))
            .map_or(0, Vec::len);
        for idx in 0..target_len {
            if !meter.read_mut(1, guard) {
                let _ = finish_virt_meter(meter, guard);
                mark_interrupted(st);
                return false;
            }
            let v = dl(st).unwrap().virt.as_deref().unwrap().targets_by_role[&t][idx];
            if !send_hyp_virt(ix, st, v, b, guard) {
                let _ = finish_virt_meter(meter, guard);
                return false;
            }
        }
    }
    let demand_targets_len = dl(st)
        .and_then(|x| x.virt.as_deref())
        .and_then(|v| v.demanded_targets.get(&b))
        .map_or(0, Vec::len);
    for idx in 0..demand_targets_len {
        if !meter.read_mut(1, guard) {
            let _ = finish_virt_meter(meter, guard);
            mark_interrupted(st);
            return false;
        }
        let wake = {
            let vu = dl(st).unwrap().virt.as_deref().unwrap();
            let v = vu.demanded_targets[&b][idx];
            if vu.target_roles_seen.contains(&(t, v)) {
                vu.demands
                    .get(&(v, b))
                    .filter(|cids| !cids.is_empty())
                    .map(|cids| (v, cids.len()))
            } else {
                None
            }
        };
        if let Some((v, demand_len)) = wake {
            let vu = ds(st).virt.as_deref_mut().unwrap();
            if !vec_push_admit(
                &mut vu.replay_queue,
                VirtReplay::Holder {
                    target: v,
                    atom: b,
                    role: t,
                    holder: prem,
                    demand_len,
                    next_f: 0,
                },
                guard,
            ) {
                let _ = finish_virt_meter(meter, guard);
                mark_interrupted(st);
                return false;
            }
        }
    }
    let inelig_len = dl(st)
        .and_then(|x| x.virt.as_deref())
        .map_or(0, |v| v.ineligible_rl.len());
    if inelig_len > 0 {
        found.rule = "all";
        for idx in 0..inelig_len {
            if !meter.read_mut(1, guard) {
                let _ = finish_virt_meter(meter, guard);
                mark_interrupted(st);
                return false;
            }
            let d = dl(st).unwrap();
            let ir = d.virt.as_deref().unwrap().ineligible_rl[idx];
            if d.store.is_dead(ir.clause as usize) || !ix.roles.sub(ir.role, t) {
                continue;
            }
            let h_body = match prem {
                VirtHolderPrem::Unit => &[][..],
                VirtHolderPrem::Clause(hid) => d.store.clauses[hid as usize].c.body(),
            };
            let rcl = &d.store.clauses[ir.clause as usize].c;
            let without = Some(Lit::rl(ir.fun, ir.role));
            let add = Lit::f(ir.fun, b);
            let Some(bytes) =
                side_two_body_bytes(h_body, rcl.body(), rcl.head(), without, Some(add))
            else {
                guard.speculative_overflow();
                let _ = finish_virt_meter(meter, guard);
                mark_interrupted(st);
                return false;
            };
            if !found.push_admitted(
                bytes,
                || merge_two_body(h_body, rcl.body(), rcl.head(), without, Some(add)),
                guard,
            ) {
                let _ = finish_virt_meter(meter, guard);
                mark_interrupted(st);
                return false;
            }
            guard
                .dl()
                .virt_stats
                .materialized_f
                .fetch_add(1, Ordering::Relaxed);
        }
    }
    if !finish_virt_meter(meter, guard) {
        mark_interrupted(st);
        return false;
    }
    true
}

/// Registers an eligible single-head role premise `(f, rprem)` reaching target(s) `v1` (and
/// optional `v2`): updates target compatibility, delivers `Hyp(B)` for existing universal
/// holders, wakes prior `Pred` demands on `v1`/`v2`, and materializes eager fallback
/// conclusions only against any ineligible universal holders.
#[allow(clippy::too_many_arguments)]
fn virt_on_edge<S: Sink>(
    ix: &Index,
    st: &mut State,
    f: Ex,
    rprem: VirtRolePrem,
    v1: Ex,
    v2: Option<Ex>,
    role_side: &Side,
    found: &mut Found,
    guard: &mut Guard<'_, S>,
) -> bool {
    let dx = dix(ix);
    let r = rprem.role();
    if let VirtRolePrem::Clause(_, s) = rprem
        && st.subs.contains(&f)
        && role_of(ix, f).is_some_and(|ur| ix.roles.sub(ur, s))
    {
        return true;
    }
    if virt_admit(st, guard).is_none() {
        return false;
    }
    guard
        .dl()
        .virt_stats
        .deferred_edges
        .fetch_add(1, Ordering::Relaxed);
    let meter = Meter::new(Bill::Work);
    for v in [Some(v1), v2].into_iter().flatten() {
        let mut sup_ok = true;
        for_each_super_role(&ix.roles, r, |t| {
            if !meter.read_mut(1, guard) {
                sup_ok = false;
                return false;
            }
            let newly_added = {
                let vu = ds(st).virt.as_deref_mut().unwrap();
                match set_insert_admit(&mut vu.target_roles_seen, (t, v), guard) {
                    Some(true) => {
                        if !map_vec_push_admit(&mut vu.targets_by_role, t, v, guard) {
                            sup_ok = false;
                            return false;
                        }
                        true
                    }
                    Some(false) => false,
                    None => {
                        sup_ok = false;
                        return false;
                    }
                }
            };
            if newly_added {
                let fillers_len = dl(st)
                    .and_then(|x| x.virt.as_deref())
                    .and_then(|vu| vu.fillers_by_role.get(&t))
                    .map_or(0, Vec::len);
                for idx in 0..fillers_len {
                    if !meter.read_mut(1, guard) {
                        sup_ok = false;
                        return false;
                    }
                    let b = dl(st).unwrap().virt.as_deref().unwrap().fillers_by_role[&t][idx];
                    if !send_hyp_virt(ix, st, v, b, guard) {
                        sup_ok = false;
                        return false;
                    }
                }
            }
            true
        });
        if !sup_ok {
            let _ = finish_virt_meter(meter, guard);
            mark_interrupted(st);
            return false;
        }
        // Wake prior Pred demands on `v` matching any existing virtual universal holder above `r`.
        let atoms_len = dl(st)
            .and_then(|x| x.virt.as_deref())
            .and_then(|vu| vu.demanded_atoms_by_target.get(&v))
            .map_or(0, Vec::len);
        for idx in 0..atoms_len {
            if !meter.read_mut(1, guard) {
                let _ = finish_virt_meter(meter, guard);
                mark_interrupted(st);
                return false;
            }
            let b = dl(st)
                .unwrap()
                .virt
                .as_deref()
                .unwrap()
                .demanded_atoms_by_target[&v][idx];
            if holds_succ(ix, dx, st, Lit::f(f, b)) {
                continue;
            }
            let mut has_holder = false;
            let mut scan_ok = true;
            for_each_super_role(&ix.roles, r, |t| {
                if !meter.read_mut(1, guard) {
                    scan_ok = false;
                    return false;
                }
                let vu = dl(st).unwrap().virt.as_deref().unwrap();
                if vu
                    .holders
                    .get(&(t, b))
                    .is_some_and(|hl| hl.unit || !hl.clauses.is_empty())
                {
                    has_holder = true;
                    return false;
                }
                true
            });
            if !scan_ok {
                let _ = finish_virt_meter(meter, guard);
                mark_interrupted(st);
                return false;
            }
            if has_holder {
                let demand_len = dl(st)
                    .unwrap()
                    .virt
                    .as_deref()
                    .unwrap()
                    .demands
                    .get(&(v, b))
                    .map_or(0, Vec::len);
                if demand_len > 0 {
                    let vu = ds(st).virt.as_deref_mut().unwrap();
                    if !vec_push_admit(
                        &mut vu.replay_queue,
                        VirtReplay::Edge {
                            target: v,
                            atom: b,
                            fun: f,
                            role: rprem,
                            demand_len,
                            next_cid: 0,
                        },
                        guard,
                    ) {
                        let _ = finish_virt_meter(meter, guard);
                        mark_interrupted(st);
                        return false;
                    }
                }
            }
        }
    }
    let inelig_len = dl(st)
        .and_then(|x| x.virt.as_deref())
        .map_or(0, |vu| vu.ineligible_holders.len());
    if inelig_len > 0 {
        found.rule = "univ";
        for idx in 0..inelig_len {
            if !meter.read_mut(1, guard) {
                let _ = finish_virt_meter(meter, guard);
                mark_interrupted(st);
                return false;
            }
            let d = dl(st).unwrap();
            let ih = d.virt.as_deref().unwrap().ineligible_holders[idx];
            if !ix.roles.sub(r, ih.role) {
                continue;
            }
            let add = Lit::f(f, ih.filler);
            match ih.clause {
                None => {
                    let Some(bytes) = side_parts_bytes(role_side, &[], &[], None, Some(add)) else {
                        guard.speculative_overflow();
                        let _ = finish_virt_meter(meter, guard);
                        mark_interrupted(st);
                        return false;
                    };
                    if !found.push_admitted(bytes, || with_exact(role_side, add), guard) {
                        let _ = finish_virt_meter(meter, guard);
                        mark_interrupted(st);
                        return false;
                    }
                }
                Some((hid, hd)) => {
                    if d.store.is_dead(hid as usize) {
                        continue;
                    }
                    let hcl = &d.store.clauses[hid as usize].c;
                    let w = Some(Lit::x(hd));
                    let Some(bytes) =
                        side_parts_bytes(role_side, hcl.body(), hcl.head(), w, Some(add))
                    else {
                        guard.speculative_overflow();
                        let _ = finish_virt_meter(meter, guard);
                        mark_interrupted(st);
                        return false;
                    };
                    if !found.push_admitted(
                        bytes,
                        || merge_parts(role_side, hcl.body(), hcl.head(), w, Some(add)),
                        guard,
                    ) {
                        let _ = finish_virt_meter(meter, guard);
                        mark_interrupted(st);
                        return false;
                    }
                }
            }
            guard
                .dl()
                .virt_stats
                .materialized_f
                .fetch_add(1, Ordering::Relaxed);
        }
    }
    if !finish_virt_meter(meter, guard) {
        mark_interrupted(st);
        return false;
    }
    true
}

/// Indexes every `X(a)` body atom of returned `PredC` clause `cid` from `v` as an
/// outstanding demand in `VirtUniv`. Bills every scanned body literal to the work and
/// cancellation meter and marks `st` interrupted before returning `false` on stop or
/// admission refusal.
fn virt_record_demand<S: Sink>(st: &mut State, v: Ex, cid: u32, out: &mut S) -> bool {
    let meter = Meter::new(Bill::Work);
    let body_len = out.dl().table.get(cid).body().len();
    for bi in 0..body_len {
        if !meter.read_mut(1, out) {
            let _ = finish_virt_meter(meter, out);
            mark_interrupted(st);
            return false;
        }
        let l = out.dl().table.get(cid).body()[bi];
        if l.kind() != X {
            continue;
        }
        let a = l.atom();
        let Some(vu) = virt_admit(st, out) else {
            let _ = finish_virt_meter(meter, out);
            mark_interrupted(st);
            return false;
        };
        let is_new = !vu.demands.contains_key(&(v, a));
        let Some(bound) = map_vec_push_bound(&vu.demands, &(v, a)).and_then(|b1| {
            if is_new {
                map_vec_push_bound(&vu.demanded_targets, &a)
                    .and_then(|b2| b1.checked_add(b2))
                    .and_then(|b12| {
                        map_vec_push_bound(&vu.demanded_atoms_by_target, &v)
                            .and_then(|b3| b12.checked_add(b3))
                    })
            } else {
                Some(b1)
            }
        }) else {
            out.speculative_overflow();
            let _ = finish_virt_meter(meter, out);
            mark_interrupted(st);
            return false;
        };
        if bound > 0 && !out.admit_dl(bound) {
            let _ = finish_virt_meter(meter, out);
            mark_interrupted(st);
            return false;
        }
        let mut delta = map_vec_push(&mut vu.demands, (v, a), cid);
        if is_new {
            delta += map_vec_push(&mut vu.demanded_targets, a, v);
            delta += map_vec_push(&mut vu.demanded_atoms_by_target, v, a);
        }
        if bound > 0 {
            out.commit_dl(bound, delta);
        }
    }
    if !finish_virt_meter(meter, out) {
        mark_interrupted(st);
        return false;
    }
    true
}

/// Checked byte size of merging two body slices and a filtered head slice plus optional
/// added head literal.
#[inline]
fn side_two_body_bytes(
    body1: &[Lit],
    body2: &[Lit],
    head: &[Lit],
    without: Option<Lit>,
    add: Option<Lit>,
) -> Option<usize> {
    let b_len = body1.len().checked_add(body2.len())?;
    let extra = head.iter().filter(|&&l| Some(l) != without).count();
    let h_len = extra.checked_add(usize::from(add.is_some()))?;
    side_exact_bytes(b_len, h_len)
}

/// Builds `(body1 + body2, (head \ {without}) + add)` with exact capacity.
fn merge_two_body(
    body1: &[Lit],
    body2: &[Lit],
    head: &[Lit],
    without: Option<Lit>,
    add: Option<Lit>,
) -> Side {
    let mut b = Vec::with_capacity(body1.len() + body2.len());
    b.extend_from_slice(body1);
    b.extend_from_slice(body2);
    let extra = head.iter().filter(|&&l| Some(l) != without).count();
    let mut h = Vec::with_capacity(extra + usize::from(add.is_some()));
    h.extend(head.iter().copied().filter(|&l| Some(l) != without));
    if let Some(a) = add {
        h.push(a);
    }
    (b, h)
}

/// Whether `holder_atom` also produces `(t_earlier, filler)` for some superrole `t_earlier`
/// of `s` that precedes `current_sup` in [`for_each_super_role`]. Used for zero-allocation
/// deduplication when a single holder clause matches multiple superroles of `s`.
#[inline]
fn holder_seen_under_earlier_super_role(
    ix: &Index,
    s: Role,
    current_sup: Role,
    holder_atom: Ex,
    filler: Ex,
) -> bool {
    if current_sup == s {
        return false;
    }
    let mut dup = false;
    for_each_super_role(&ix.roles, s, |earlier| {
        if earlier == current_sup {
            return false;
        }
        if universal_rows(ix, holder_atom).any(|(r0, b0)| r0 == earlier && b0 == filler) {
            dup = true;
            return false;
        }
        true
    });
    dup
}

/// Visits every live virtual holder body matching `(s, b)` (deduplicated across superroles of
/// `s`, preferring `Unit` over conditional clauses), billing raw posting reads to `meter`.
/// Returns `Ok(true)` if finished, `Ok(false)` if `cb` returned `false`, `Err(())` if `meter`
/// stopped.
#[allow(clippy::too_many_arguments)]
fn for_each_virt_holder_for_role_metered<S: Sink>(
    ix: &Index,
    d: &DlSt,
    vu: &VirtUniv,
    s: Role,
    b: Ex,
    meter: &Meter,
    out: &mut S,
    mut cb: impl FnMut(&[Lit], &mut S) -> bool,
) -> Result<bool, ()> {
    let mut has_unit = false;
    let mut matching_sups = 0usize;
    let mut meter_ok = true;
    for_each_super_role(&ix.roles, s, |t| {
        if !meter.read_mut(1, out) {
            meter_ok = false;
            return false;
        }
        if let Some(hl) = vu.holders.get(&(t, b)) {
            if hl.unit {
                has_unit = true;
                return false;
            }
            if !hl.clauses.is_empty() {
                matching_sups += 1;
            }
        }
        true
    });
    if !meter_ok {
        return Err(());
    }
    if has_unit {
        return Ok(cb(&[], out));
    }
    if matching_sups == 0 {
        return Ok(true);
    }
    let mut keep_going = true;
    for_each_super_role(&ix.roles, s, |t| {
        let Some(hl) = vu.holders.get(&(t, b)) else {
            return true;
        };
        for &hid in &hl.clauses {
            if !meter.read_mut(1, out) {
                meter_ok = false;
                return false;
            }
            if d.store.is_dead(hid as usize) {
                continue;
            }
            let hcl = &d.store.clauses[hid as usize].c;
            if matching_sups > 1
                && let [hl_lit] = hcl.head()
                && holder_seen_under_earlier_super_role(ix, s, t, hl_lit.atom(), b)
            {
                continue;
            }
            if !cb(hcl.body(), out) {
                keep_going = false;
                return false;
            }
        }
        true
    });
    if !meter_ok {
        return Err(());
    }
    Ok(keep_going)
}

/// Visits every live virtual universal-over-Skolem premise `(holder_body, role_body)` for
/// `F(f, b)`, billing all raw posting reads to `meter`.
fn for_each_virt_f_partner_metered<S: Sink>(
    ix: &Index,
    st: &State,
    f: Ex,
    b: Ex,
    meter: &Meter,
    out: &mut S,
    mut cb: impl FnMut(&[Lit], &[Lit]) -> bool,
) -> bool {
    let Some(d) = dl(st) else {
        return true;
    };
    let Some(vu) = d.virt.as_deref() else {
        return true;
    };
    let unit_r = st.subs.contains(&f).then(|| role_of(ix, f)).flatten();
    if let Some(ur) = unit_r {
        let mut emitted_empty = false;
        let res = for_each_virt_holder_for_role_metered(ix, d, vu, ur, b, meter, out, |hb, _| {
            if hb.is_empty() {
                emitted_empty = true;
            }
            cb(hb, &[])
        });
        match res {
            Ok(true) => {
                // Unit holder + unit role (`∅ → B(f(x))`) subsumes all other virtual proofs.
                if emitted_empty {
                    return true;
                }
            }
            Ok(false) | Err(()) => return false,
        }
    }
    let Some(rids) = d.store.by_f.get(&f) else {
        return true;
    };
    for &rid in rids {
        if !meter.read_mut(1, out) {
            return false;
        }
        if d.store.is_dead(rid as usize) {
            continue;
        }
        let rcl = &d.store.clauses[rid as usize].c;
        let [hl] = rcl.head() else {
            continue;
        };
        if hl.kind() != RL || hl.fun() != f || !rcl.body().iter().all(|l| l.kind() == X) {
            continue;
        }
        let s = hl.atom();
        if unit_r.is_some_and(|ur| ix.roles.sub(ur, s)) {
            continue;
        }
        match for_each_virt_holder_for_role_metered(ix, d, vu, s, b, meter, out, |hb, _| {
            cb(hb, rcl.body())
        }) {
            Ok(true) => {}
            Ok(false) | Err(()) => return false,
        }
    }
    true
}

/// Visits every materialized and virtual partner premise for `l` over `f(x)` in a cautious
/// unrooted run (for a non-counted/safe Skolem function when `dx.counting`), billing every
/// raw posting read to `meter`.
/// Callback receives `(body1, body2, head, without, is_virtual)`.
#[allow(clippy::too_many_arguments)]
fn for_each_partner_succ_virt_metered<S: Sink>(
    ix: &Index,
    dx: &DlIx,
    st: &State,
    l: Lit,
    meter: &Meter,
    out: &mut S,
    mut cb: impl FnMut(&[Lit], &[Lit], &[Lit], Option<Lit>, bool) -> bool,
) -> bool {
    if holds_succ(ix, dx, st, l) {
        return meter.read_mut(1, out) && cb(&[], &[], &[], None, false);
    }
    let Some(d) = dl(st) else {
        return true;
    };
    if !d.store.for_each_with_succ_metered(
        l,
        |n| meter.read_mut(n, out),
        |i| {
            let cl = &d.store.clauses[i as usize].c;
            cb(cl.body(), &[], cl.head(), Some(l), false)
        },
    ) {
        return false;
    }
    if l.kind() == F {
        return for_each_virt_f_partner_metered(ix, st, l.fun(), l.atom(), meter, out, |hb, rb| {
            cb(hb, rb, &[], None, true)
        });
    }
    true
}

/// Visits each need `(need_idx, lit)` of clause `cid` in a single linear forward pass
/// without holding a borrow of `guard.dl().table` across `cb`, billing each body literal
/// read (and optional `single_ry`) to `meter`. Returns `false` if `meter` stops; otherwise
/// `true` (even if `cb` stops early).
#[allow(clippy::too_many_arguments)]
fn for_each_virt_need_metered<S: Sink>(
    cid: u32,
    c_body_len: usize,
    f: Ex,
    single_ry: Option<Role>,
    meter: &Meter,
    guard: &mut Guard<'_, S>,
    mut cb: impl FnMut(usize, Lit, &mut Guard<'_, S>) -> bool,
) -> bool {
    let mut j = 0usize;
    for bi in 0..c_body_len {
        if !meter.read_mut(1, guard) {
            return false;
        }
        let l = guard.dl().table.get(cid).body()[bi];
        if l.kind() != X {
            continue;
        }
        if !cb(j, Lit::f(f, l.atom()), guard) {
            return true;
        }
        j += 1;
    }
    if let Some(r) = single_ry {
        if !meter.read_mut(1, guard) {
            return false;
        }
        let _ = cb(j, Lit::rl(f, r), guard);
    }
    true
}

/// Finds the smallest existential restriction `e >= start_f` reaching successor `v`, billing
/// raw candidate reads to `meter`. Returns `Err(())` if `meter` stops (updating `*resume_f`
/// to the scan position so a later resumption or interrupt check stays accurate).
fn next_reaching_from_metered<S: Sink>(
    dx: &DlIx,
    st: &State,
    v: Ex,
    start_f: Ex,
    resume_f: &mut Ex,
    meter: &Meter,
    out: &mut S,
) -> Result<Option<Ex>, ()> {
    let explicit = dl(st).map_or(&[][..], |x| x.edges_to(v));
    let ei = explicit.partition_point(|&(e, _)| e < start_f);
    let next_exp = explicit.get(ei).map(|&(e, _)| e);
    if dx.of_hyp.contains_key(&v) {
        if !meter.read_mut(1, out) {
            return Err(());
        }
        return Ok(next_exp);
    }
    let unit_candidates = dx.by_succ.get(&v).map_or(&[][..], Vec::as_slice);
    let mut ui = unit_candidates.partition_point(|&e| e < start_f);
    while ui < unit_candidates.len() && !st.subs.contains(&unit_candidates[ui]) {
        if !meter.read_mut(1, out) {
            *resume_f = unit_candidates[ui];
            return Err(());
        }
        ui += 1;
    }
    if !meter.read_mut(1, out) {
        if let Some(&ue) = unit_candidates.get(ui) {
            *resume_f = next_exp.map_or(ue, |ee| ee.min(ue));
        }
        return Err(());
    }
    let next_unit = unit_candidates.get(ui).copied();
    Ok(match (next_exp, next_unit) {
        (Some(ee), Some(ue)) => Some(ee.min(ue)),
        (Some(ee), None) => Some(ee),
        (None, Some(ue)) => Some(ue),
        (None, None) => None,
    })
}

/// Outcome of one resumable step of [`drain_virt_replay_step`].
enum ReplayStep {
    Empty,
    Skipped,
    Progressed,
    Stopped,
}

#[inline]
fn pop_virt_replay(vu: &mut VirtUniv) {
    vu.replay_head += 1;
    if vu.replay_head >= vu.replay_queue.len() {
        vu.replay_queue.clear();
        vu.replay_head = 0;
    }
}

/// Runs one resumable unit of pending virtual universal-over-Skolem replay from `VirtUniv`'s
/// queue, metering raw scans and admitting temporary buffers. On interruption or budget stop,
/// leaves the unfinished replay queued and marks the context interrupted.
fn drain_virt_replay_step<S: Sink>(
    ix: &Index,
    st: &mut State,
    guard: &mut Guard<'_, S>,
) -> ReplayStep {
    let item = {
        let Some(vu) = dl(st).and_then(|x| x.virt.as_deref()) else {
            return ReplayStep::Empty;
        };
        let Some(&item) = vu.replay_queue.get(vu.replay_head) else {
            return ReplayStep::Empty;
        };
        item
    };
    let dx = dix(ix);
    match item {
        VirtReplay::Holder {
            target: v,
            atom: b,
            role: t,
            holder: hprem,
            demand_len,
            mut next_f,
        } => {
            if demand_len == 0 {
                pop_virt_replay(ds(st).virt.as_deref_mut().unwrap());
                return ReplayStep::Skipped;
            }
            if let VirtHolderPrem::Clause(hid) = hprem {
                let d = dl(st).unwrap();
                let vu = d.virt.as_deref().unwrap();
                if d.store.is_dead(hid as usize)
                    || vu.holders.get(&(t, b)).is_some_and(|hl| hl.unit)
                {
                    pop_virt_replay(ds(st).virt.as_deref_mut().unwrap());
                    return ReplayStep::Skipped;
                }
            }
            let meter = Meter::new(Bill::Work);
            loop {
                let mut resume_f = next_f;
                let next =
                    next_reaching_from_metered(dx, st, v, next_f, &mut resume_f, &meter, guard);
                let f = match next {
                    Ok(Some(f)) => f,
                    Ok(None) => {
                        let ok = finish_virt_meter(meter, guard);
                        if !ok {
                            mark_interrupted(st);
                            return ReplayStep::Stopped;
                        }
                        pop_virt_replay(ds(st).virt.as_deref_mut().unwrap());
                        return ReplayStep::Skipped;
                    }
                    Err(()) => {
                        if let Some(VirtReplay::Holder { next_f: slot, .. }) = ds(st)
                            .virt
                            .as_deref_mut()
                            .and_then(|vu| vu.replay_queue.get_mut(vu.replay_head))
                        {
                            *slot = resume_f;
                        }
                        let _ = finish_virt_meter(meter, guard);
                        mark_interrupted(st);
                        return ReplayStep::Stopped;
                    }
                };
                if holds_succ(ix, dx, st, Lit::f(f, b)) {
                    if f == Ex::MAX {
                        let ok = finish_virt_meter(meter, guard);
                        if !ok {
                            mark_interrupted(st);
                            return ReplayStep::Stopped;
                        }
                        pop_virt_replay(ds(st).virt.as_deref_mut().unwrap());
                        return ReplayStep::Skipped;
                    }
                    next_f = f + 1;
                    continue;
                }
                let mut found_guard = Guard::new(&mut *guard);
                let mut found = Found::default();
                let mut matched_any = false;
                let mut ok = true;
                {
                    let d = dl(st).unwrap();
                    let h_body = match hprem {
                        VirtHolderPrem::Unit => &[][..],
                        VirtHolderPrem::Clause(hid) => d.store.clauses[hid as usize].c.body(),
                    };
                    let unit_r = st.subs.contains(&f).then(|| role_of(ix, f)).flatten();
                    let mut run_for_role = |r_body: &[Lit],
                                            found: &mut Found,
                                            found_guard: &mut Guard<'_, _>|
                     -> bool {
                        matched_any = true;
                        let Some(comb_bytes) = side_two_body_bytes(h_body, r_body, &[], None, None)
                        else {
                            found_guard.speculative_overflow();
                            return false;
                        };
                        let Some(need) = found.held_bytes().checked_add(comb_bytes) else {
                            found_guard.speculative_overflow();
                            return false;
                        };
                        if !found_guard.ensure_admitted(need) {
                            return false;
                        }
                        let combined = merge_two_body(h_body, r_body, &[], None, None);
                        found.set_extra_bytes(comb_bytes);
                        let cids = d.virt.as_deref().unwrap().demands[&(v, b)].as_slice();
                        let limit = demand_len.min(cids.len());
                        for &cid in &cids[..limit] {
                            if !meter.read_mut(1, found_guard) {
                                drop(combined);
                                found.set_extra_bytes(0);
                                found_guard.release_to(found.held_bytes());
                                return false;
                            }
                            found_guard
                                .dl()
                                .virt_stats
                                .demanded_joins
                                .fetch_add(1, Ordering::Relaxed);
                            if !pred(
                                ix,
                                st,
                                f,
                                cid,
                                Some((Lit::f(f, b), &combined)),
                                found,
                                found_guard,
                            ) {
                                drop(combined);
                                found.set_extra_bytes(0);
                                found_guard.release_to(found.held_bytes());
                                return false;
                            }
                        }
                        drop(combined);
                        found.set_extra_bytes(0);
                        found_guard.release_to(found.held_bytes());
                        true
                    };
                    if let Some(ur) = unit_r
                        && ix.roles.sub(ur, t)
                        && !run_for_role(&[], &mut found, &mut found_guard)
                    {
                        ok = false;
                    }
                    if ok && let Some(rids) = d.store.by_f.get(&f) {
                        for &rid in rids {
                            if !meter.read_mut(1, &mut found_guard) {
                                ok = false;
                                break;
                            }
                            if d.store.is_dead(rid as usize) {
                                continue;
                            }
                            let rcl = &d.store.clauses[rid as usize].c;
                            let [hl] = rcl.head() else {
                                continue;
                            };
                            if hl.kind() != RL
                                || hl.fun() != f
                                || !rcl.body().iter().all(|l| l.kind() == X)
                            {
                                continue;
                            }
                            let s = hl.atom();
                            if !ix.roles.sub(s, t) || unit_r.is_some_and(|ur| ix.roles.sub(ur, s)) {
                                continue;
                            }
                            if !run_for_role(rcl.body(), &mut found, &mut found_guard) {
                                ok = false;
                                break;
                            }
                        }
                    }
                }
                if !ok {
                    drop(found);
                    drop(found_guard);
                    if let Some(VirtReplay::Holder { next_f: slot, .. }) = ds(st)
                        .virt
                        .as_deref_mut()
                        .and_then(|vu| vu.replay_queue.get_mut(vu.replay_head))
                    {
                        *slot = f;
                    }
                    let _ = finish_virt_meter(meter, guard);
                    mark_interrupted(st);
                    return ReplayStep::Stopped;
                }
                if matched_any {
                    drain_admitted(ix, st, found, &mut found_guard);
                    let stopped = found_guard.stopped()
                        || st.interrupted
                        || dl(st).is_some_and(|x| x.store.interrupted);
                    drop(found_guard);
                    let meter_ok = finish_virt_meter(meter, guard);
                    if stopped || !meter_ok {
                        if let Some(VirtReplay::Holder { next_f: slot, .. }) = ds(st)
                            .virt
                            .as_deref_mut()
                            .and_then(|vu| vu.replay_queue.get_mut(vu.replay_head))
                        {
                            *slot = f;
                        }
                        mark_interrupted(st);
                        return ReplayStep::Stopped;
                    }
                    let vu = ds(st).virt.as_deref_mut().unwrap();
                    if f == Ex::MAX {
                        pop_virt_replay(vu);
                    } else if let Some(VirtReplay::Holder { next_f: slot, .. }) =
                        vu.replay_queue.get_mut(vu.replay_head)
                    {
                        *slot = f + 1;
                    }
                    return ReplayStep::Progressed;
                }
                drop(found);
                drop(found_guard);
                if f == Ex::MAX {
                    let ok = finish_virt_meter(meter, guard);
                    if !ok {
                        mark_interrupted(st);
                        return ReplayStep::Stopped;
                    }
                    pop_virt_replay(ds(st).virt.as_deref_mut().unwrap());
                    return ReplayStep::Skipped;
                }
                next_f = f + 1;
            }
        }
        VirtReplay::Edge {
            target: v,
            atom: b,
            fun: f,
            role: rprem,
            demand_len,
            next_cid,
        } => {
            if next_cid >= demand_len || holds_succ(ix, dx, st, Lit::f(f, b)) {
                pop_virt_replay(ds(st).virt.as_deref_mut().unwrap());
                return ReplayStep::Skipped;
            }
            if let VirtRolePrem::Clause(rid, s) = rprem {
                let d = dl(st).unwrap();
                if d.store.is_dead(rid as usize)
                    || (st.subs.contains(&f)
                        && role_of(ix, f).is_some_and(|ur| ix.roles.sub(ur, s)))
                {
                    pop_virt_replay(ds(st).virt.as_deref_mut().unwrap());
                    return ReplayStep::Skipped;
                }
            }
            let cid = {
                let vu = dl(st).unwrap().virt.as_deref().unwrap();
                let Some(cids) = vu.demands.get(&(v, b)) else {
                    pop_virt_replay(ds(st).virt.as_deref_mut().unwrap());
                    return ReplayStep::Skipped;
                };
                let Some(&cid) = cids.get(next_cid) else {
                    pop_virt_replay(ds(st).virt.as_deref_mut().unwrap());
                    return ReplayStep::Skipped;
                };
                cid
            };
            let meter = Meter::new(Bill::Work);
            let mut found_guard = Guard::new(&mut *guard);
            let mut found = Found::default();
            let mut ok = true;
            {
                let d = dl(st).unwrap();
                let vu = d.virt.as_deref().unwrap();
                let (s, r_body) = match rprem {
                    VirtRolePrem::Unit(r) => (r, &[][..]),
                    VirtRolePrem::Clause(rid, s) => (s, d.store.clauses[rid as usize].c.body()),
                };
                let res = for_each_virt_holder_for_role_metered(
                    ix,
                    d,
                    vu,
                    s,
                    b,
                    &meter,
                    &mut found_guard,
                    |h_body, found_guard| {
                        let Some(comb_bytes) = side_two_body_bytes(h_body, r_body, &[], None, None)
                        else {
                            found_guard.speculative_overflow();
                            return false;
                        };
                        let Some(need) = found.held_bytes().checked_add(comb_bytes) else {
                            found_guard.speculative_overflow();
                            return false;
                        };
                        if !found_guard.ensure_admitted(need) {
                            return false;
                        }
                        let combined = merge_two_body(h_body, r_body, &[], None, None);
                        found.set_extra_bytes(comb_bytes);
                        found_guard
                            .dl()
                            .virt_stats
                            .demanded_joins
                            .fetch_add(1, Ordering::Relaxed);
                        let p_ok = pred(
                            ix,
                            st,
                            f,
                            cid,
                            Some((Lit::f(f, b), &combined)),
                            &mut found,
                            found_guard,
                        );
                        drop(combined);
                        found.set_extra_bytes(0);
                        found_guard.release_to(found.held_bytes());
                        p_ok
                    },
                );
                if !matches!(res, Ok(true)) {
                    ok = false;
                }
            }
            if !ok {
                drop(found);
                drop(found_guard);
                let _ = finish_virt_meter(meter, guard);
                mark_interrupted(st);
                return ReplayStep::Stopped;
            }
            drain_admitted(ix, st, found, &mut found_guard);
            let stopped = found_guard.stopped()
                || st.interrupted
                || dl(st).is_some_and(|x| x.store.interrupted);
            drop(found_guard);
            let meter_ok = finish_virt_meter(meter, guard);
            if stopped || !meter_ok {
                mark_interrupted(st);
                return ReplayStep::Stopped;
            }
            let vu = ds(st).virt.as_deref_mut().unwrap();
            let next = next_cid + 1;
            if next >= demand_len {
                pop_virt_replay(vu);
            } else if let Some(VirtReplay::Edge { next_cid: slot, .. }) =
                vu.replay_queue.get_mut(vu.replay_head)
            {
                *slot = next;
            }
            ReplayStep::Progressed
        }
    }
}

/// Whether the restriction on ground inferences leaves out the conclusion `s` of one: it
/// has a body and holds neither x nor y, so that every literal is over constants and
/// successor terms `f_e(u)` of constants.
pub(super) fn restricted(lits: &Lits, inv: impl Fn(Role) -> Option<Role> + Copy, s: &Side) -> bool {
    !s.0.is_empty()
        && s.0
            .iter()
            .chain(&s.1)
            .all(|&l| l.kind() == XL && no_xy(lits.view(l, inv)))
}

/// Whether a literal holds neither x nor y, so that its terms are constants and successor
/// terms of constants.
pub(super) fn no_xy(v: super::dl_clause::XLit) -> bool {
    use super::dl_clause::terms_of;
    let (ts, n) = terms_of(v);
    ts[..n]
        .iter()
        .all(|t| matches!(t, RTerm::C(_) | RTerm::Fc(..)))
}

/// For an existential restriction `d = ∃r.N_v` into a singleton class, in a rooted run, its
/// role and the constant v, so that `d(t)` gives `r(t, v)` and the successor's context
/// over v in place of a successor term of t.
pub(super) fn into_nominal(ix: &Index, d: Ex) -> Option<(Role, u32)> {
    let dx = dix(ix);
    dx.root?;
    let h = ix.head(d);
    let Node::Exist(r, filler) = h.node else {
        return None;
    };
    if dx.counting {
        // The local and ground at-most rules both take edges to constants. An
        // explicit value needs only that edge and the range facts at the value.
        // Minimum-cardinality witnesses with fresh fillers retain their distinct
        // successor terms, including when the filler implies a singleton.
        let Node::Nominal(value) = ix.head(filler).node else {
            return None;
        };
        let (_, bound) = dx.nom.as_ref()?.offset(r)?;
        return (bound == 1).then_some((r, value));
    }
    singleton_of(ix, h.succ).map(|v| (r, v))
}

/// The constant v when the class `a` is below the singleton `N_v` through told subsumers
/// and conjuncts alone, so that `a(t)` gives `t ≈ v` under no other premise. The search
/// looks at no more than [`SINGLETON_SEEN`] classes and answers `None` past them.
///
/// It runs on every existential the unfolding and the rules at constants meet, so it holds
/// its classes in arrays on the stack and allocates nothing. A search whose classes to
/// visit outgrow [`SINGLETON_OPEN`] starts again in [`singleton_of_on_heap`], which gives
/// the same answer with vectors.
pub(super) fn singleton_of(ix: &Index, a: Ex) -> Option<u32> {
    let mut todo = [a; SINGLETON_OPEN];
    let mut open = 1;
    let mut seen = [a; SINGLETON_SEEN];
    let mut met = 0;
    while open > 0 {
        open -= 1;
        let b = todo[open];
        if seen[..met].contains(&b) {
            continue;
        }
        if met == SINGLETON_SEEN {
            return None;
        }
        seen[met] = b;
        met += 1;
        let h = ix.head(b);
        let told = ix.told_of(h);
        let conj = match h.node {
            Node::Nominal(v) => return Some(v),
            Node::Conj(p, q) => Some((p, q)),
            _ => None,
        };
        if open + 2 + told.len() > SINGLETON_OPEN {
            return singleton_of_on_heap(ix, a);
        }
        if let Some((p, q)) = conj {
            todo[open] = p;
            todo[open + 1] = q;
            open += 2;
        }
        todo[open..open + told.len()].copy_from_slice(told);
        open += told.len();
    }
    None
}

/// [`singleton_of`] with vectors, for a search that outgrows its arrays.
fn singleton_of_on_heap(ix: &Index, a: Ex) -> Option<u32> {
    let mut todo = vec![a];
    let mut seen: Vec<Ex> = Vec::new();
    while let Some(b) = todo.pop() {
        if seen.contains(&b) || seen.len() == SINGLETON_SEEN {
            continue;
        }
        seen.push(b);
        let h = ix.head(b);
        match h.node {
            Node::Nominal(v) => return Some(v),
            Node::Conj(p, q) => todo.extend([p, q]),
            _ => {}
        }
        todo.extend_from_slice(ix.told_of(h));
    }
    None
}

/// The classes [`singleton_of`] looks at for one existential, at most.
const SINGLETON_SEEN: usize = 65;

/// The classes [`singleton_of`] holds on the stack to visit.
const SINGLETON_OPEN: usize = 256;

/// Whether the context of `st` is a hypothetical successor that [`derive`] lets send a
/// conclusion with an empty body over constants to the root in place of storing it, item
/// 804's promotion: the run has the root and the context has the empty
/// core, takes no fact and holds no negative assumption.
pub(super) fn can_promote(dx: &DlIx, st: &State) -> bool {
    dx.root.is_some() && dl(st).is_some_and(|x| x.empty_core && x.neg.is_empty())
}

fn promotes(dx: &DlIx, st: &State) -> bool {
    can_promote(dx, st) && dl(st).is_some_and(|x| !x.taking_fact)
}

/// For the unit `d`, the name of a minimum that another can entail, the conjunction of
/// its witnesses, which then waits in the context until the units are taken, [`flush`]
/// releasing it (F24, "The order between number restrictions").
pub fn defer<S: Sink>(ix: &Index, st: &mut State, d: Ex, out: &mut S) -> Option<Ex> {
    let dx = ix.dl.as_deref()?;
    if dx.blockers.is_empty() || !dx.blockers.contains_key(&d) {
        return None;
    }
    let w = dx.witnesses.get(&d).copied()?;
    let x = ds_admit(st, out)?;
    if !vec_push_admit(&mut x.pending, d, out) {
        x.store.interrupted = true;
        return None;
    }
    Some(w)
}

/// Whether the context holds, as a unit, a minimum that entails the minimum `d`.
fn blocked(dx: &DlIx, st: &State, d: Ex) -> bool {
    dx.blockers
        .get(&d)
        .is_some_and(|hs| hs.iter().any(|h| st.subs.contains(h)))
}

/// Outcome of [`blocked_clause`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BlockerScan {
    /// A unit, body, or live stored clause blocks witness expansion.
    Blocked,
    /// No blocker was found and the run may continue.
    Clear,
    /// The run's bounds (`Sink::go_on`) stopped the scan before completion.
    Aborted,
}

/// Charges clause-blocker scan reads in [`WORK_READS`] chunks with remainder carry and
/// polls [`Sink::go_on`] whenever work is charged so cancellation, deadlines, memory
/// limits, and stepped-mode local work bounds all halt long scans promptly.
struct BlockerMeter<'a, 'g, S: Sink> {
    rem: usize,
    out: &'a mut Guard<'g, S>,
    aborted: bool,
}

impl<S: Sink> BlockerMeter<'_, '_, S> {
    #[inline]
    fn tick(&mut self, reads: usize) -> bool {
        self.rem = self.rem.saturating_add(reads);
        if self.rem < WORK_READS {
            return true;
        }
        let work = self.rem / WORK_READS;
        self.rem %= WORK_READS;
        self.out.worked(work);
        if !self.out.go_on() {
            self.aborted = true;
            return false;
        }
        true
    }
}

/// Whether clause `c` with maximal `X` literal `d` (a minimum name with witness `w`)
/// is blocked from expanding `w`: by a unit blocker, a body blocker (`G₁(x) ∈ Γ`), or
/// a live stored clause subsuming the weakened conclusion (item 896, R1a).
fn blocked_clause<S: Sink>(
    dx: &DlIx,
    st: &mut State,
    c: &Clause,
    d: Ex,
    w: Ex,
    out: &mut Guard<'_, S>,
) -> BlockerScan {
    let Some(bs) = dx.blockers.get(&d) else {
        return BlockerScan::Clear;
    };
    let rem = dl(st).map_or(0, |x| x.scan_reads as usize);
    let mut meter = BlockerMeter {
        rem,
        out,
        aborted: false,
    };
    let save = |st: &mut State, rem: usize| {
        if let Some(x) = st.extra.as_mut().and_then(|e| e.dl.as_deref_mut()) {
            x.scan_reads = rem as u8;
        }
    };
    for &h in bs {
        if !meter.tick(1) {
            save(st, meter.rem);
            return BlockerScan::Aborted;
        }
        if st.subs.contains(&h) {
            save(st, meter.rem);
            return BlockerScan::Blocked;
        }
    }
    let body = c.body();
    if !body.is_empty() {
        for &h in bs {
            if !meter.tick(1) {
                save(st, meter.rem);
                return BlockerScan::Aborted;
            }
            if body.binary_search(&Lit::x(h)).is_ok() {
                save(st, meter.rem);
                return BlockerScan::Blocked;
            }
        }
    }
    let Some(x) = st.extra.as_mut().and_then(|e| e.dl.as_deref_mut()) else {
        return BlockerScan::Clear;
    };
    let mut reads = 0usize;
    let hit = x.store.has_clause_blocker(
        body,
        c.head(),
        Lit::x(d),
        Lit::x(w),
        bs,
        WORK_READS,
        &mut reads,
        |r| {
            let n = std::mem::take(r);
            meter.tick(n)
        },
    );
    if !meter.aborted && reads > 0 {
        meter.tick(reads);
    }
    x.scan_reads = meter.rem as u8;
    if meter.aborted {
        BlockerScan::Aborted
    } else if hit {
        BlockerScan::Blocked
    } else {
        BlockerScan::Clear
    }
}

/// What a run that counts or has the root does when an existential restriction reaches a
/// successor after the successor sent clauses over the predecessor, item 1229 (F24). Pred
/// takes each such clause once, with the restrictions that reach the successor when it
/// comes, and drops it when the successor sends it again over a later link. A restriction
/// reaches a successor late as a unit derived later, as a unit that had an edge to another
/// successor before, or under the eager strategy as a second edge into a shared successor,
/// whose replay takes only the literal that made the edge. In these runs Pred's conclusion
/// can name the restriction's own successor term, in a role atom over it with counting or
/// in an equality with a constant in a rooted run, so the late restriction could miss what
/// the clause gives it. The context replays every clause the successor sent with the
/// late restriction in Pred. Tests exercise the containment and the original behavior.
pub fn late_unit_mode() -> u8 {
    #[cfg(test)]
    if let Some(m) = LATE_UNIT_MODE_TEST.with(|c| c.get()) {
        return m;
    }
    2
}

#[cfg(test)]
thread_local! {
    static LATE_UNIT_MODE_TEST: std::cell::Cell<Option<u8>> = const { std::cell::Cell::new(None) };
}

/// The test override of [`late_unit_mode`] on this thread, which a saturation hands to its
/// helper threads with [`set_late_unit_mode_test`] so that it reaches every worker.
#[cfg(test)]
pub(super) fn late_unit_mode_test() -> Option<u8> {
    LATE_UNIT_MODE_TEST.with(|c| c.get())
}

#[cfg(test)]
pub(super) fn set_late_unit_mode_test(mode: Option<u8>) {
    LATE_UNIT_MODE_TEST.with(|c| c.set(mode));
}

#[cfg(test)]
pub(super) fn with_late_unit_mode_override<R>(mode: u8, f: impl FnOnce() -> R) -> R {
    struct Reset(Option<u8>);
    impl Drop for Reset {
        fn drop(&mut self) {
            LATE_UNIT_MODE_TEST.with(|c| c.set(self.0));
        }
    }
    let prev = LATE_UNIT_MODE_TEST.with(|c| c.replace(Some(mode)));
    let _reset = Reset(prev);
    f()
}

/// Whether to enable item 1061's experimental shared root facts in a test.
pub fn shared_facts_switch() -> bool {
    #[cfg(test)]
    if let Some(on) = SHARED_FACTS_TEST.with(|c| c.get()) {
        return on;
    }
    false
}

#[cfg(test)]
thread_local! {
    static SHARED_FACTS_TEST: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
    static FORWARD_FACTS_TEST: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

/// Whether item 1061's forwarding of root units to predecessors is on when shared facts
/// are enabled in a test.
pub fn forward_facts_switch() -> bool {
    #[cfg(test)]
    if let Some(on) = FORWARD_FACTS_TEST.with(|c| c.get()) {
        return on;
    }
    true
}

#[cfg(test)]
pub(super) fn with_forward_facts_override<R>(on: bool, f: impl FnOnce() -> R) -> R {
    struct Reset(Option<bool>);
    impl Drop for Reset {
        fn drop(&mut self) {
            FORWARD_FACTS_TEST.with(|c| c.set(self.0));
        }
    }
    let prev = FORWARD_FACTS_TEST.with(|c| c.replace(Some(on)));
    let _reset = Reset(prev);
    f()
}

#[cfg(test)]
pub(super) fn with_shared_facts_override<R>(on: bool, f: impl FnOnce() -> R) -> R {
    struct Reset(Option<bool>);
    impl Drop for Reset {
        fn drop(&mut self) {
            SHARED_FACTS_TEST.with(|c| c.set(self.0));
        }
    }
    let prev = SHARED_FACTS_TEST.with(|c| c.replace(Some(on)));
    let _reset = Reset(prev);
    f()
}

#[cfg(test)]
thread_local! {
    /// Test-only failing-control bitmask for G6: bit 0 omits live non-root unit `PredC`,
    /// bit 1 omits late non-root unit `PredC` replay in `dedge`/`back`.
    static G6_SKIP_PREDC_TEST: std::cell::Cell<u8> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
pub(super) fn with_g6_skip_predc_override<R>(mask: u8, f: impl FnOnce() -> R) -> R {
    struct Reset(u8);
    impl Drop for Reset {
        fn drop(&mut self) {
            G6_SKIP_PREDC_TEST.with(|c| c.set(self.0));
        }
    }
    let prev = G6_SKIP_PREDC_TEST.with(|c| c.replace(mask));
    let _reset = Reset(prev);
    f()
}

#[inline]
fn skip_non_root_live_predc() -> bool {
    #[cfg(test)]
    {
        G6_SKIP_PREDC_TEST.with(|c| c.get() & 1 != 0)
    }
    #[cfg(not(test))]
    {
        false
    }
}

#[inline]
fn skip_non_root_late_predc() -> bool {
    #[cfg(test)]
    {
        G6_SKIP_PREDC_TEST.with(|c| c.get() & 2 != 0)
    }
    #[cfg(not(test))]
    {
        false
    }
}

/// Whether `st` (a non-root context) currently has at least one eligible ordinary edge
/// reaching successor `v` (an existential restriction with `into_nominal(ix, e).is_none()`).
pub(super) fn has_eligible_ordinary_edge(ix: &Index, dx: &DlIx, st: &State, v: Ex) -> bool {
    if let Some(x) = dl(st)
        && x.edges_to(v)
            .iter()
            .any(|&(e, _)| into_nominal(ix, e).is_none())
    {
        return true;
    }
    if dx.of_hyp.contains_key(&v) {
        return false;
    }
    dx.by_succ.get(&v).is_some_and(|es| {
        es.iter()
            .any(|&e| st.subs.contains(&e) && into_nominal(ix, e).is_none())
    })
}

/// [`has_eligible_ordinary_edge`] for [`pred_c`], in the same order, the context's
/// explicit edges before the restrictions whose successor is `v`. A run that counts
/// checks its bounds before the probe, charges the entries the probe reads as Pred's scan
/// does, with the context's remainder carried, and charges and checks again after every
/// [`PRODUCT_POLL`] of them, so a probe that stops at its first eligible edge is charged
/// for the entries up to that edge and not for those behind it. It answers `None` on a refusal (item 1396). A run that does not
/// count probes as before, uncharged.
fn eligible_ordinary_edge_metered<S: Sink>(
    ix: &Index,
    dx: &DlIx,
    st: &mut State,
    v: Ex,
    out: &mut S,
) -> Option<bool> {
    if !dx.counting {
        return Some(has_eligible_ordinary_edge(ix, dx, st, v));
    }
    if !out.go_on() {
        return None;
    }
    let mut rem = dl(st).map_or(0, |x| x.scan_reads as usize);
    let mut read = 0usize;
    // reads one entry, charging and checking the bounds after every `PRODUCT_POLL`, and
    // answers whether the probe goes on
    let mut step = |out: &mut S| {
        rem += 1;
        read += 1;
        if read < PRODUCT_POLL {
            return true;
        }
        read = 0;
        out.worked(rem / WORK_READS);
        rem %= WORK_READS;
        out.go_on()
    };
    let mut has = false;
    let mut refused = false;
    let explicit = dl(st).map_or(&[][..], |x| x.edges_to(v));
    for &(e, _) in explicit {
        has = into_nominal(ix, e).is_none();
        refused = !step(out);
        if refused || has {
            break;
        }
    }
    if !has && !refused && !dx.of_hyp.contains_key(&v) {
        for &e in dx.by_succ.get(&v).map_or(&[][..], Vec::as_slice) {
            has = st.subs.contains(&e) && into_nominal(ix, e).is_none();
            refused = !step(out);
            if refused || has {
                break;
            }
        }
    }
    if rem >= WORK_READS {
        out.worked(rem / WORK_READS);
    }
    if let Some(x) = st.extra.as_mut().and_then(|e| e.dl.as_deref_mut()) {
        x.scan_reads = (rem % WORK_READS) as u8;
    }
    if refused { None } else { Some(has) }
}

/// Whether a run takes the rule of [`late_unit_mode`]: one that counts or has the root,
/// in which Pred's conclusion can name the restriction's successor term.
fn late_rules(dx: &DlIx) -> bool {
    dx.counting || dx.root.is_some()
}

/// The rule of [`late_unit_mode`] on a restriction `e` of the context `me` that newly
/// reaches the successor `v`, as a new unit whose EL successor is v, as a unit that had an
/// edge to v before, or as a new edge to v. Under the eager strategy two restrictions can
/// share a successor, so the second one's edge can come after the clauses did, and the
/// context replays on the edge only Pred with the literal that made it. The answer is
/// whether the rule replayed the clauses, which then include the products with that
/// literal.
///
/// `edged` says that `e` is a new unit that already had its edge to v, which is not its EL
/// successor, item 1232. Pred
/// with e and each clause v sent was then made when the later of the clause and the edge
/// came, and with each premise over `f_e(x)` that came after both, as for any restriction
/// that reaches v. The unit adds premises only for the needs of a clause that now hold of
/// `f_e(x)`, a core atom of e or a role above e's, whose premise lists become the unit
/// alone. A clause none of whose needs holds gives the products it gave before, so the
/// replay leaves it out, and [`unit_need`] tells which clauses keep their replay.
#[allow(clippy::too_many_arguments)]
pub(super) fn late<S: Sink>(
    ix: &Index,
    me: Ex,
    st: &mut State,
    e: Ex,
    v: Ex,
    kind: &str,
    edged: bool,
    found: &mut Found,
    out: &mut Guard<'_, S>,
) -> bool {
    let dx = dix(ix);
    // the root takes no Pred over the successor terms of x, and a restriction into a
    // singleton has no successor term, as in pred_c
    if dx.is_root(me) || into_nominal(ix, e).is_some() {
        return false;
    }
    let has_cids = dl(st)
        .and_then(|x| x.pred_in.get(&v))
        .is_some_and(|cids| !cids.is_empty());
    if !has_cids {
        return false;
    }
    match late_unit_mode() {
        0 => false,
        // the containment holds only for a rooted run, which classifies again without
        // the rooted rules or counting
        1 if dx.root.is_none() => false,
        1 => {
            if tracing() {
                eprintln!("TR LATE {kind} {} e={e} succ={v}", tr_ctx(st, false));
            }
            found.over = true;
            false
        }
        _ => {
            let share = dx.root.is_some() && out.dl().shared_facts;
            if share {
                let mut failed = false;
                if let Some(pend) = st
                    .extra
                    .as_mut()
                    .and_then(|x| x.dl.as_deref_mut())
                    .and_then(|x| x.root.as_deref_mut())
                    .and_then(|r| r.pred_pending.get_mut(&v))
                {
                    let mut idx = 0;
                    while idx < pend.len() {
                        let cid = pend[idx];
                        let bytes = {
                            let c = out.dl().table.get(cid);
                            side_exact_bytes(c.body().len(), c.head().len())
                        };
                        let Some(bytes) = bytes else {
                            out.speculative_overflow();
                            failed = true;
                            break;
                        };
                        found.rule = "predg";
                        if !found.reserve_one_admitted(1, bytes, out) {
                            failed = true;
                            break;
                        }
                        let side = {
                            let c = out.dl().table.get(cid);
                            (c.body().to_vec(), c.head().to_vec())
                        };
                        found.push(side);
                        out.release_to(found.held_bytes());
                        idx += 1;
                    }
                    pend.drain(..idx);
                }
                if failed {
                    mark_interrupted(st);
                    return false;
                }
            }
            if let Some(cids) = dl(st).and_then(|x| x.pred_in.get(&v)) {
                // a clause that the replay leaves out runs no Pred, whose reads poll, so the
                // scan reads each clause it visits and each literal its tests visit, in spans
                // that end at the meter's checks, charging nothing (item 1232)
                let meter = Meter::checks();
                for &cid in cids {
                    if !meter.read(1, &*out) {
                        mark_interrupted(st);
                        return false;
                    }
                    let c = out.dl().table.get(cid);
                    let skip = if share {
                        let Some(ground) =
                            constants_only_read(ix, dx, &out.dl().lits, c, &meter, &*out)
                        else {
                            mark_interrupted(st);
                            return false;
                        };
                        ground
                    } else {
                        false
                    };
                    if skip {
                        continue;
                    }
                    let left_out = edged
                        && match late_edged_mode() {
                            0 => false,
                            2 => true,
                            _ => {
                                let Some(need) = unit_need(ix, dx, st, e, c, &meter, &*out) else {
                                    mark_interrupted(st);
                                    return false;
                                };
                                !need
                            }
                        };
                    if left_out {
                        #[cfg(test)]
                        EDGED_SKIPS.with(|c| c.set(c.get() + 1));
                        continue;
                    }
                    if !pred(ix, st, e, cid, None, found, out) {
                        mark_interrupted(st);
                        return false;
                    }
                }
            }
            true
        }
    }
}

/// What the replay of a new unit over the successor of its earlier edge leaves out, item
/// 1232: the clauses none of whose needs holds of the unit's successor term, as [`late`]
/// says. Tests can replay every clause or omit the replay to exercise the repair.
pub fn late_edged_mode() -> u8 {
    #[cfg(test)]
    if let Some(m) = LATE_EDGED_TEST.with(|c| c.get()) {
        return m;
    }
    1
}

#[cfg(test)]
thread_local! {
    static LATE_EDGED_TEST: std::cell::Cell<Option<u8>> = const { std::cell::Cell::new(None) };
    /// The clauses that the replay of [`late_edged_mode`] left out on this thread.
    static EDGED_SKIPS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// The clauses that the replay of [`late_edged_mode`] left out on this thread since the
/// last call, which clears the count.
#[cfg(test)]
pub(super) fn take_edged_skips() -> usize {
    EDGED_SKIPS.with(|c| c.replace(0))
}

/// The test override of [`late_edged_mode`] on this thread, which a saturation hands to its
/// helper threads with [`set_late_edged_mode_test`].
#[cfg(test)]
pub(super) fn late_edged_mode_test() -> Option<u8> {
    LATE_EDGED_TEST.with(|c| c.get())
}

#[cfg(test)]
pub(super) fn set_late_edged_mode_test(mode: Option<u8>) {
    LATE_EDGED_TEST.with(|c| c.set(mode));
}

#[cfg(test)]
pub(super) fn with_late_edged_mode_override<R>(mode: u8, f: impl FnOnce() -> R) -> R {
    struct Reset(Option<u8>);
    impl Drop for Reset {
        fn drop(&mut self) {
            LATE_EDGED_TEST.with(|c| c.set(self.0));
        }
    }
    let prev = LATE_EDGED_TEST.with(|c| c.replace(Some(mode)));
    let _reset = Reset(prev);
    f()
}

/// Whether a need of the clause `c` in [`pred`] with the restriction `e` holds of `f_e(x)`
/// as a premise in place: a body atom `A(x)` whose `A` is in the core of a unit e, or a
/// body role atom over y whose role is above e's, or with counting off any such role atom,
/// whose single need is e's own role. Its premise list is then the unit alone, item 1232.
/// `meter` reads each body literal it visits, and `None` says that a check of the run's
/// bounds stopped it.
fn unit_need<S: Sink + ?Sized>(
    ix: &Index,
    dx: &DlIx,
    st: &State,
    e: Ex,
    c: &Clause,
    meter: &Meter,
    out: &S,
) -> Option<bool> {
    if !st.subs.contains(&e) {
        return Some(false);
    }
    let r = role_of(ix, e);
    let none = meter.scan(c.body(), out, |&l| !match l.kind() {
        X => dx.in_core(e, l.atom()),
        RY if dx.counting => r.is_some_and(|r| dx.sub(ix, r, l.atom())),
        RY => true,
        _ => false,
    })?;
    Some(!none)
}

/// Whether a context other than the root selects the ground literals in its bodies, item
/// 804's selection (F24). It is on, with item 1220's repair [`sel_partners_x`], since
/// without that repair two selected clauses of one context never meet in Hyper over x, so
/// that a run could report itself complete and miss an entailed subsumption. The repair is
/// adopted on a measured gate and its completeness is not proved.
pub fn select_ground() -> bool {
    #[cfg(test)]
    if let Some(a) = test_arm() {
        return a.select_ground;
    }
    true
}

/// Whether a rooted clause queue counts each of its head literals twice.
pub(super) fn weight_rooted_clause_heads() -> bool {
    #[cfg(test)]
    if let Some(on) = TEST_WEIGHT_CLAUSE_HEADS.with(|value| value.get()) {
        return on;
    }
    false
}

#[cfg(test)]
thread_local! {
    static TEST_WEIGHT_CLAUSE_HEADS: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

#[cfg(test)]
pub(super) fn with_weighted_clause_heads<T>(on: bool, f: impl FnOnce() -> T) -> T {
    struct Reset(Option<bool>);
    impl Drop for Reset {
        fn drop(&mut self) {
            TEST_WEIGHT_CLAUSE_HEADS.with(|value| value.set(self.0));
        }
    }
    let _reset = Reset(TEST_WEIGHT_CLAUSE_HEADS.with(|value| value.replace(Some(on))));
    f()
}

/// The settings of [`select_ground`], [`ground_body_cut`], [`sel_partners_x`] and
/// [`join_exempt`] used by a test of item 1220's lemmas.
#[cfg(test)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct TestArm {
    pub select_ground: bool,
    pub ground_body_cut: bool,
    pub sel_partners_x: bool,
    pub join_exempt: u8,
}

#[cfg(test)]
thread_local! {
    static TEST_ARM: std::cell::Cell<Option<TestArm>> = const { std::cell::Cell::new(None) };
}

/// The arm that the current thread's test set, if any.
#[cfg(test)]
pub(super) fn test_arm() -> Option<TestArm> {
    TEST_ARM.with(|a| a.get())
}

/// Sets the current thread's arm, or clears it with `None`.
#[cfg(test)]
pub(super) fn set_test_arm(a: Option<TestArm>) {
    TEST_ARM.with(|c| c.set(a));
}

/// Restores the thread's prior arm when the guard is dropped.
#[cfg(test)]
pub(super) struct TestArmGuard(Option<TestArm>);

#[cfg(test)]
impl TestArmGuard {
    pub(super) fn install(arm: Option<TestArm>) -> Self {
        Self(TEST_ARM.with(|current| current.replace(arm)))
    }
}

#[cfg(test)]
impl Drop for TestArmGuard {
    fn drop(&mut self) {
        set_test_arm(self.0);
    }
}

/// Whether a context other than the root cuts clauses with a ground or `f_e(u)` body
/// literal from non-local ground Hyper, head-side Join, and purely ground/Fc Eq/Factor
/// (item 1250). Tests can disable this cut independently of ground selection.
pub fn ground_body_cut() -> bool {
    #[cfg(test)]
    if let Some(a) = test_arm() {
        return a.ground_body_cut;
    }
    true
}

/// Whether Hyper over x takes selected clauses as partners, item 1220's repair R1 of the
/// selection: the partners of an atom over x, and in Pred from a successor over `f_e(u)`
/// the partners of an atom over `f_e(u)` ([`super::dl_root::root_pred`]). Without it two
/// selected clauses of one context never meet in such an inference. It matters only while
/// [`select_ground`] is on.
pub fn sel_partners_x() -> bool {
    #[cfg(test)]
    if let Some(a) = test_arm() {
        return a.sel_partners_x;
    }
    true
}

/// Which Joins the restriction on ground inferences exempts, part of item 1220's repair.
/// When the partners are facts that hold only under the context's core, no ancestor holds
/// them, and one Join, which resolves a single literal, leaves a ground clause with a body
/// that the restriction would drop before the next Join could discharge it. A Join whose
/// premise on the side of the head has no ground literal in its body is exempt, whatever
/// the residual head. Tests can apply the restriction to every Join or exempt every Join.
pub fn join_exempt() -> u8 {
    #[cfg(test)]
    if let Some(a) = test_arm() {
        return a.join_exempt;
    }
    2
}

/// Whether the restriction leaves out the conclusion `c` of a Join whose premise on the
/// side of the head has the body `hb`.
/// Zero-allocation equivalent of `join_restricted` over borrowed body/head slices.
#[allow(clippy::too_many_arguments)]
pub(super) fn join_restricted_parts(
    lits: &Lits,
    inv: impl Fn(Role) -> Option<Role> + Copy,
    hb: &[Lit],
    b1: &[Lit],
    b2: &[Lit],
    without_b2: Option<Lit>,
    h1: &[Lit],
    without_h1: Option<Lit>,
    h2: &[Lit],
) -> bool {
    match join_exempt() {
        1 => false,
        2 if !hb
            .iter()
            .any(|&l| l.kind() == XL && no_xy(lits.view(l, inv))) =>
        {
            false
        }
        _ => {
            let has_body = !b1.is_empty() || b2.iter().any(|&l| Some(l) != without_b2);
            if !has_body {
                return false;
            }
            b1.iter()
                .copied()
                .chain(b2.iter().copied().filter(|&l| Some(l) != without_b2))
                .chain(h1.iter().copied().filter(|&l| Some(l) != without_h1))
                .chain(h2.iter().copied())
                .all(|l| l.kind() == XL && no_xy(lits.view(l, inv)))
        }
    }
}

/// Computes `(sel, gbody)` for a clause of a context other than the root. A clause whose
/// body holds a literal without x or y (a ground or `f_e(u)` literal, a ground marker
/// among them) gets `sel = select_ground()` and `gbody = select_ground() || ground_body_cut()`.
/// `gbody` cuts non-local ground Hyper, head-side Join, and purely ground/Fc Eq/Factor
/// even when `select_ground` is off (item 1250), while `sel` gates mixed non-local
/// Eq/Factor and (without [`sel_partners_x`]) Hyper-over-x / Fc-Pred partners.
pub(super) fn selection_flags(
    lits: &Lits,
    inv: impl Fn(Role) -> Option<Role> + Copy,
    c: &Clause,
) -> (bool, bool) {
    let has_gbody = selected_always(lits, inv, c);
    (
        select_ground() && has_gbody,
        (select_ground() || ground_body_cut()) && has_gbody,
    )
}

/// Whether `c`'s body holds a literal mentioning neither x nor y (plain ground or `f_e(u)`).
pub(super) fn selected_always(
    lits: &Lits,
    inv: impl Fn(Role) -> Option<Role> + Copy,
    c: &Clause,
) -> bool {
    c.body()
        .iter()
        .any(|&l| l.kind() == XL && no_xy(lits.view(l, inv)))
}

/// Whether an inference on the literal `v` is local to its context, so that a selected
/// clause and a marker may be its premises: the literal holds a successor term of the
/// context, mixes `x` or `y` with a successor term of a constant, is an inequality over
/// `x` or `y`, or is a role atom over `x` or `y` other than `s(y, x)`. No predecessor
/// sees such a literal (ordinary `pred` refuses `r(x, u)` and `pred_ready` refuses the
/// rest), so no other context can make the inference for it.
pub(super) fn local(v: super::dl_clause::XLit) -> bool {
    use super::dl_clause::{XLit, terms_of};
    let (ts, n) = terms_of(v);
    let ts = &ts[..n];
    let has_xy = ts.iter().any(|t| matches!(t, RTerm::X | RTerm::Y));
    ts.iter().any(|t| matches!(t, RTerm::Fx(_)))
        || has_xy
            && (ts.iter().any(|t| matches!(t, RTerm::Fc(..)))
                || matches!(v, XLit::Ne(..))
                || matches!(
                    v,
                    XLit::Role(_, a, b)
                        if !matches!((a, b), (RTerm::X, RTerm::Y) | (RTerm::Y, RTerm::X))
                ))
}

/// [`local`], extended with diagonal atoms `XLit::Atom(d, RTerm::X)` produced by
/// [`diagonal_literal`] for `Node::SelfLoop(_)` and `dx.self_atoms`. `Eqs::admits_parts`
/// admits `Eq(x ↦ u)` on those atoms in every context while `pred_ready` refuses them, so
/// full selection must keep them local in `dl_eq`.
pub(super) fn local_in(ix: &Index, dx: &DlIx, v: super::dl_clause::XLit) -> bool {
    local(v)
        || matches!(
            v,
            super::dl_clause::XLit::Atom(d, RTerm::X)
                if matches!(ix.head(d).node, super::index::Node::SelfLoop(_))
                    || dx.self_atoms.binary_search(&d).is_ok()
        )
}

/// Whether a clause's residual head carries a non-`pred_ready` literal mentioning `x`, `y`,
/// or `f_s(x)` that is strictly dominated under `Rooted::gt` by the `no_xy` maximal atom or
/// role `v_max`.
///
/// Under `Rooted::gt`, a `no_xy` maximal literal dominates a non-`pred_ready` `!no_xy`
/// literal in two cases:
/// 1. a plain ground atom `A(u)` or `r(u₁, u₂)` dominating `x ≉ w`, `y ≉ w`, or `x ≉ y`,
/// 2. a constant-successor atom `A(f_e(u))` or `r(f_e(u), …)` dominating a non-`pred_ready`
///    literal over `x` or `y` (`B(x)`, `r(x, x)`, `r(x, u)`, `r(y, y)`, `r(y, u)`,
///    `x ≈ f_e'(w)`, `y ≈ f_e'(w)`, `x ≉ t`, `y ≉ t`) or a local-successor atom or role
///    (`B(f_s(x))`, `r(x, f_s(x))`, `r(u', f_s(x))`, `r(y, f_s(x))`) ordered below `v_max`
///    by `Rooted::succ_key`.
///
/// Leaving such a clause cut on `v_max` deadlocks it because `pred_ready` refuses the clause
/// while the dominated literal is absent from `maximal_rooted`.
#[inline]
fn lit_is_dominated(
    ord: &super::dl_clause::Rooted<'_>,
    v_max: super::dl_clause::XLit,
    has_fc: bool,
    m: Lit,
    without: Option<Lit>,
) -> bool {
    use super::dl_clause::XLit;
    if Some(m) == without {
        return false;
    }
    if !has_fc {
        if m.kind() != XL {
            return false;
        }
        let mv = ord.lits.view(m, ord.inv);
        !no_xy(mv) && matches!(mv, XLit::Ne(..)) && ord.gt(v_max, mv)
    } else {
        match m.kind() {
            X => true,
            F | RL => ord.gt(v_max, ord.lits.view(m, ord.inv)),
            XL => {
                let mv = ord.lits.view(m, ord.inv);
                if no_xy(mv) {
                    return false;
                }
                let pred_ok = matches!(
                    mv,
                    XLit::Atom(_, RTerm::Y)
                        | XLit::Role(_, RTerm::X, RTerm::Y)
                        | XLit::Role(_, RTerm::Y, RTerm::X)
                ) || matches!(
                    mv,
                    XLit::Eq(a, b)
                        if [a, b]
                            .iter()
                            .all(|t| matches!(t, RTerm::X | RTerm::Y | RTerm::C(_)))
                );
                !pred_ok && ord.gt(v_max, mv)
            }
            _ => false,
        }
    }
}

/// Metered domination predicate (via [`lit_is_dominated`]): scans `head` in spans through
/// `meter`, returning `None` once a bounds check stops the meter, or `Some(found)`.
#[allow(clippy::too_many_arguments)]
pub(super) fn has_dominated_local_head<S: Sink + ?Sized>(
    meter: &Meter,
    out: &S,
    ix: &Index,
    dx: &DlIx,
    lits: &Lits,
    v_max: super::dl_clause::XLit,
    head: &[Lit],
    without: Option<Lit>,
) -> Option<bool> {
    use super::dl_clause::{Rooted, XLit, ground_total, terms_of};
    if head.len() <= usize::from(without.is_some())
        || !matches!(v_max, XLit::Atom(..) | XLit::Role(..))
        || !no_xy(v_max)
    {
        return Some(false);
    }
    let (ts, n) = terms_of(v_max);
    let has_fc = ts[..n].iter().any(|t| matches!(t, RTerm::Fc(..)));
    let inv = |r: Role| dx.inv(ix, r);
    let ord = Rooted {
        ix,
        lits,
        inv: &inv,
        ground_total: ground_total(),
        total_named: false,
    };
    meter
        .scan(head, out, |&m| {
            !lit_is_dominated(&ord, v_max, has_fc, m, without)
        })
        .map(|all_not_dom| !all_not_dom)
}

/// Counting-metered domination predicate (via [`lit_is_dominated`]): invokes
/// `step(found, out)` before each head literal read (charging counting work and checking
/// bounds), returning `None` on refusal or `Some(found)`.
#[allow(clippy::too_many_arguments)]
pub(super) fn has_dominated_local_head_scanning<S: Sink>(
    ix: &Index,
    dx: &DlIx,
    v_max: super::dl_clause::XLit,
    head: &[Lit],
    without: Option<Lit>,
    found: &mut Found,
    out: &mut S,
    mut step: impl FnMut(&mut Found, &mut S) -> bool,
) -> Option<bool> {
    use super::dl_clause::{Rooted, XLit, ground_total, terms_of};
    if head.len() <= usize::from(without.is_some())
        || !matches!(v_max, XLit::Atom(..) | XLit::Role(..))
        || !no_xy(v_max)
    {
        return Some(false);
    }
    let (ts, n) = terms_of(v_max);
    let has_fc = ts[..n].iter().any(|t| matches!(t, RTerm::Fc(..)));
    let inv = |r: Role| dx.inv(ix, r);
    let gt = ground_total();
    for &m in head {
        if !step(found, out) {
            return None;
        }
        let lits = &out.dl().lits;
        let ord = Rooted {
            ix,
            lits,
            inv: &inv,
            ground_total: gt,
            total_named: false,
        };
        if lit_is_dominated(&ord, v_max, has_fc, m, without) {
            return Some(true);
        }
    }
    Some(false)
}

/// Scratch bytes per element needed by [`prune`] on a product premise list with length >= 2:
/// covers both `sort_by_key` scratch (`size_of::<Side>()`) and `keep`
/// (`size_of::<(Side, u64, u64, bool)>()`).
pub(super) const PRUNE_SCRATCH_ELEM: usize = std::mem::size_of::<(Side, u64, u64, bool)>();

#[inline]
pub(super) fn side_cap_bytes(s: &Side) -> usize {
    (s.0.capacity() + s.1.capacity()) * std::mem::size_of::<Lit>()
}

/// Checked byte size of [`side(c, without)`] before allocation.
#[inline]
pub(super) fn side_bytes(c: &Clause, without: Lit) -> Option<usize> {
    let h_len = c.head().iter().filter(|&&l| l != without).count();
    side_exact_bytes(c.body().len(), h_len)
}

#[inline]
pub(super) fn prod_inner_bytes(lists_cap: usize, lists: &[Vec<Side>], base: &Side) -> usize {
    use std::mem::size_of;
    side_cap_bytes(base)
        + lists_cap * size_of::<Vec<Side>>()
        + lists
            .iter()
            .map(|l| l.capacity() * size_of::<Side>() + l.iter().map(side_cap_bytes).sum::<usize>())
            .sum::<usize>()
}

/// Checked byte size of an exact-capacity `(body, head)` `Side`.
#[inline]
pub(super) fn side_exact_bytes(b_len: usize, h_len: usize) -> Option<usize> {
    b_len
        .checked_add(h_len)?
        .checked_mul(std::mem::size_of::<Lit>())
}

/// Checked byte size of [`merge_parts`] before allocating the `Side`.
#[inline]
pub(super) fn side_parts_bytes(
    prem: &Side,
    part_body: &[Lit],
    part_head: &[Lit],
    without: Option<Lit>,
    add: Option<Lit>,
) -> Option<usize> {
    let b_len = prem.0.len().checked_add(part_body.len())?;
    let extra = part_head.iter().filter(|&&l| Some(l) != without).count();
    let h_len = prem
        .1
        .len()
        .checked_add(extra)?
        .checked_add(usize::from(add.is_some()))?;
    side_exact_bytes(b_len, h_len)
}

/// Builds the merged conclusion `(body, head)` with exact capacity directly from `prem`
/// and a borrowed partner slice without intermediate allocations or reallocations.
pub(super) fn merge_parts(
    prem: &Side,
    part_body: &[Lit],
    part_head: &[Lit],
    without: Option<Lit>,
    add: Option<Lit>,
) -> Side {
    let b_len = prem.0.len() + part_body.len();
    let mut b = Vec::with_capacity(b_len);
    b.extend_from_slice(&prem.0);
    b.extend_from_slice(part_body);
    let extra = part_head.iter().filter(|&&l| Some(l) != without).count();
    let h_len = prem.1.len() + extra + usize::from(add.is_some());
    let mut h = Vec::with_capacity(h_len);
    h.extend_from_slice(&prem.1);
    h.extend(part_head.iter().copied().filter(|&l| Some(l) != without));
    if let Some(a) = add {
        h.push(a);
    }
    (b, h)
}

/// Builds `(a.0, a.1 + [l])` with exact capacity and no reallocation.
#[inline]
pub(super) fn with_exact(a: &Side, l: Lit) -> Side {
    merge_parts(a, &[], &[], None, Some(l))
}

/// Builds `(a.0 + b.0, a.1 + b.1)` with exact capacity and no reallocation.
#[inline]
pub(super) fn merge_exact(a: &Side, b: &Side) -> Side {
    merge_parts(a, &b.0, &b.1, None, None)
}

/// Builds `(a.0 + b.0, a.1 + b.1 + [l])` with exact capacity and no reallocation.
#[inline]
pub(super) fn merge_with_exact(a: &Side, b: &Side, l: Lit) -> Side {
    merge_parts(a, &b.0, &b.1, None, Some(l))
}

/// What the rules on one clause or unit give: single conclusions, and choices of one
/// premise from every list of a product, which [`drain`] derives one at a time so that a
/// wide case analysis is never held whole. A product of a ground inference is marked, and
/// the choices that the restriction on ground inferences leaves out are not derived.
#[derive(Default)]
pub(super) struct Found {
    /// Index reads left in the current prepaid counting block.
    pub(super) count_reads_left: u8,
    one: Vec<(Side, &'static str)>,
    one_side_bytes: usize,
    prods: Vec<(Vec<Vec<Side>>, Side, bool, &'static str)>,
    prods_bytes: usize,
    /// caller-owned live working bytes (such as the active `prem = side(c, l)` in
    /// `process`) currently covered by the caller's `Found` guard alongside `one` and
    /// `prods`; must be cleared back to `0` after the buffer drops and before `drain`
    extra_bytes: usize,
    /// set when an inference has more choices than a context enumerates, which passes the
    /// run's bound on derived conclusions instead
    pub(super) over: bool,
    /// the rule that makes the conclusions pushed next, for the derivation trace
    pub(super) rule: &'static str,
    /// whether the conclusions are the root's, for the derivation trace
    pub(super) root: bool,
}

#[cfg(test)]
impl Found {
    /// The number of products, for tests.
    pub(super) fn products_len(&self) -> usize {
        self.prods.len()
    }
    /// The premise lists of product `i`, for tests.
    pub(super) fn product_lists(&self, i: usize) -> &[Vec<Side>] {
        &self.prods[i].0
    }
    /// The rule that each product is traced under, for tests.
    pub(super) fn product_rules(&self) -> Vec<&'static str> {
        self.prods.iter().map(|p| p.3).collect()
    }
    /// The direct (non-product) conclusions collected so far, for tests.
    pub(super) fn one_sides(&self) -> Vec<Side> {
        self.one.iter().map(|(s, _)| s.clone()).collect()
    }
    /// The direct conclusions in order, each with the rule that made it, for tests.
    pub(super) fn one_traced(&self) -> Vec<(Side, &'static str)> {
        self.one.clone()
    }
    /// Marks this batch as unconditionally exhausted, for tests.
    pub(super) fn mark_over(&mut self) {
        self.over = true;
    }
}

impl Found {
    pub(super) fn push(&mut self, s: Side) {
        self.one_side_bytes += side_cap_bytes(&s);
        self.one.push((s, self.rule));
    }
    /// Pre-admits `Found::one` geometric growth (including realloc overlap) plus `side_bytes`
    /// for `add_count` forthcoming single conclusions through `guard`, then reserves capacity
    /// in `self.one`. Returns `false` (leaving `self.one` untouched) on overflow or refusal.
    pub(super) fn reserve_one_admitted<S: Sink>(
        &mut self,
        add_count: usize,
        side_bytes: usize,
        guard: &mut Guard<'_, S>,
    ) -> bool {
        if add_count == 0 {
            return true;
        }
        let Some(need_len) = self.one.len().checked_add(add_count) else {
            guard.speculative_overflow();
            return false;
        };
        let elem = std::mem::size_of::<(Side, &'static str)>();
        let cap = self.one.capacity();
        let held = self.held_bytes();
        if need_len > cap {
            let target_cap = match cap.checked_mul(2) {
                Some(d) => need_len.max(d.max(4)),
                None => need_len,
            };
            let Some(new_cap_bytes) = target_cap.checked_mul(elem) else {
                guard.speculative_overflow();
                return false;
            };
            let old_cap_bytes = cap * elem;
            let Some(realloc_peak) = held.checked_add(new_cap_bytes) else {
                guard.speculative_overflow();
                return false;
            };
            let Some(post_peak) = (held - old_cap_bytes)
                .checked_add(new_cap_bytes)
                .and_then(|b| b.checked_add(side_bytes))
            else {
                guard.speculative_overflow();
                return false;
            };
            if !guard.ensure_admitted(realloc_peak.max(post_peak)) {
                return false;
            }
            self.one.reserve_exact(target_cap - self.one.len());
        } else {
            let Some(peak) = held.checked_add(side_bytes) else {
                guard.speculative_overflow();
                return false;
            };
            if !guard.ensure_admitted(peak) {
                return false;
            }
        }
        true
    }
    /// Pre-admits one single conclusion of `side_bytes` (plus any `Found::one` realloc
    /// overlap) through `guard` before invoking `make()`, pushes it into `self.one`, and
    /// releases any temporary realloc overlap while keeping `held_bytes()` admitted.
    pub(super) fn push_admitted<S: Sink>(
        &mut self,
        side_bytes: usize,
        make: impl FnOnce() -> Side,
        guard: &mut Guard<'_, S>,
    ) -> bool {
        if !self.reserve_one_admitted(1, side_bytes, guard) {
            return false;
        }
        let s = make();
        debug_assert_eq!(side_cap_bytes(&s), side_bytes);
        self.push(s);
        guard.release_to(self.held_bytes());
        true
    }
    /// [`Found::push_admitted`] with a `make` that reads through a meter and may stop:
    /// `make` gets the guard to read through, and a `None` from it releases the admission
    /// down to what the conclusions here hold and answers false.
    pub(super) fn try_push_admitted<S: Sink>(
        &mut self,
        side_bytes: usize,
        make: impl FnOnce(&Guard<'_, S>) -> Option<Side>,
        guard: &mut Guard<'_, S>,
    ) -> bool {
        if !self.reserve_one_admitted(1, side_bytes, guard) {
            return false;
        }
        let Some(s) = make(guard) else {
            guard.release_to(self.held_bytes());
            return false;
        };
        debug_assert_eq!(side_cap_bytes(&s), side_bytes);
        self.push(s);
        guard.release_to(self.held_bytes());
        true
    }
    /// Pre-admits `Found::prods` geometric growth (including realloc overlap) plus
    /// `prod_bytes` (the forthcoming `lists` and `base` payloads built after admission)
    /// plus `prune_scratch` on top of `self.held_bytes() + extra_live` (any live caller
    /// setup buffers already covered by `guard`), then reserves capacity in `self.prods`.
    /// Returns `false` (leaving `self.prods` untouched) on overflow or refusal.
    pub(super) fn reserve_prod_admitted<S: Sink>(
        &mut self,
        prod_bytes: usize,
        prune_scratch: usize,
        extra_live: usize,
        guard: &mut Guard<'_, S>,
    ) -> bool {
        let Some(need_len) = self.prods.len().checked_add(1) else {
            guard.speculative_overflow();
            return false;
        };
        let elem = std::mem::size_of::<(Vec<Vec<Side>>, Side, bool, &'static str)>();
        let cap = self.prods.capacity();
        let Some(live) = self.held_bytes().checked_add(extra_live) else {
            guard.speculative_overflow();
            return false;
        };
        let Some(total_new) = prod_bytes.checked_add(prune_scratch) else {
            guard.speculative_overflow();
            return false;
        };
        if need_len > cap {
            let target_cap = match cap.checked_mul(2) {
                Some(d) => need_len.max(d.max(4)),
                None => need_len,
            };
            let Some(new_cap_bytes) = target_cap.checked_mul(elem) else {
                guard.speculative_overflow();
                return false;
            };
            let old_cap_bytes = cap * elem;
            let Some(realloc_peak) = live.checked_add(new_cap_bytes) else {
                guard.speculative_overflow();
                return false;
            };
            let Some(post_peak) = (live - old_cap_bytes)
                .checked_add(new_cap_bytes)
                .and_then(|b| b.checked_add(total_new))
            else {
                guard.speculative_overflow();
                return false;
            };
            if !guard.ensure_admitted(realloc_peak.max(post_peak)) {
                return false;
            }
            self.prods.reserve_exact(target_cap - self.prods.len());
        } else {
            let Some(peak) = live.checked_add(total_new) else {
                guard.speculative_overflow();
                return false;
            };
            if !guard.ensure_admitted(peak) {
                return false;
            }
        }
        true
    }
    /// Pre-admits `Found::prods` growth plus `prod_bytes` and `prune_scratch` on top of
    /// `self.held_bytes() + extra_live`, constructs `(lists, base)` via `make()` only
    /// AFTER slot admission (so incoming payloads never overlap a moving realloc of
    /// `self.prods`), pushes the pruned product, and releases temporary scratch/overlap
    /// down to `self.held_bytes() + extra_live`.
    pub(super) fn push_product_admitted<S: Sink>(
        &mut self,
        prod_bytes: usize,
        prune_scratch: usize,
        extra_live: usize,
        ground: bool,
        make: impl FnOnce() -> (Vec<Vec<Side>>, Side),
        guard: &mut Guard<'_, S>,
    ) -> bool {
        if !self.reserve_prod_admitted(prod_bytes, prune_scratch, extra_live, guard) {
            return false;
        }
        let (lists, base) = make();
        debug_assert_eq!(
            prod_inner_bytes(lists.capacity(), &lists, &base),
            prod_bytes
        );
        self.products_of(lists, base, ground);
        let want = self
            .held_bytes()
            .checked_add(extra_live)
            .expect("extra_live admitted");
        guard.release_to(want);
        true
    }
    /// Each choice of one premise from every list, merged with `base`.
    pub(super) fn products(&mut self, lists: Vec<Vec<Side>>, base: Side) {
        self.products_of(lists, base, false);
    }
    /// [`Found::products`] for a product whose lists `guard` already holds admitted, with
    /// their pruning read through `read` ([`prune_with`]). The caller admitted the push of
    /// the product with [`Found::reserve_prod_admitted`], and pruning keeps each list's
    /// capacity, so that what the product holds is what was admitted. False once read
    /// answers false, with the product dropped.
    pub(super) fn products_read<F: FnMut(usize) -> bool>(
        &mut self,
        mut lists: Vec<Vec<Side>>,
        base: Side,
        read: &mut F,
    ) -> bool {
        if lists.iter().any(|l| l.is_empty()) {
            return true;
        }
        for l in &mut lists {
            if !prune_with(l, read) {
                return false;
            }
        }
        self.prods_bytes += prod_inner_bytes(lists.capacity(), &lists, &base);
        self.prods.push((lists, base, false, self.rule));
        true
    }
    /// [`Found::products`] for a ground inference, whose choices the restriction filters.
    #[cfg(test)]
    pub(super) fn ground_products(&mut self, lists: Vec<Vec<Side>>, base: Side) {
        self.products_of(lists, base, true);
    }
    /// A pure ground side cannot prune a side that mentions `x` or `y` when
    /// the base is ground. [`restricted`] can discard the smaller ground choice
    /// while the larger choice survives.
    pub(super) fn ground_products_in(
        &mut self,
        mut lists: Vec<Vec<Side>>,
        base: Side,
        lits: &Lits,
        inv: impl Fn(Role) -> Option<Role> + Copy,
    ) {
        if lists.iter().any(|l| l.is_empty()) {
            return;
        }
        if side_has_xy(lits, inv, &base) {
            for l in &mut lists {
                prune(l);
            }
        } else {
            for l in &mut lists {
                prune_ground(l, lits, inv);
            }
        }
        self.prods_bytes += prod_inner_bytes(lists.capacity(), &lists, &base);
        self.prods.push((lists, base, true, self.rule));
    }
    /// Sets the caller-owned working buffer bytes currently live alongside `one` and
    /// `prods` under the same `Found` guard.
    #[inline]
    pub(super) fn set_extra_bytes(&mut self, bytes: usize) {
        self.extra_bytes = bytes;
    }
    /// Returns the caller-owned live working buffer bytes tracked on `Found`.
    #[inline]
    pub(super) fn extra_bytes(&self) -> usize {
        self.extra_bytes
    }
    /// The bytes that the conclusions and products waiting here hold, their vectors'
    /// capacities included, tracked incrementally in O(1).
    #[inline]
    pub(super) fn held_bytes(&self) -> usize {
        use std::mem::size_of;
        self.one.capacity() * size_of::<(Side, &str)>()
            + self.one_side_bytes
            + self.prods.capacity() * size_of::<(Vec<Vec<Side>>, Side, bool, &str)>()
            + self.prods_bytes
            + self.extra_bytes
    }
    fn products_of(&mut self, mut lists: Vec<Vec<Side>>, base: Side, ground: bool) {
        if lists.iter().any(|l| l.is_empty()) {
            return;
        }
        for l in &mut lists {
            prune(l);
        }
        self.prods_bytes += prod_inner_bytes(lists.capacity(), &lists, &base);
        self.prods.push((lists, base, ground, self.rule));
    }
}

#[cfg(test)]
std::thread_local! {
    static TEST_TRACE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[cfg(test)]
pub(super) struct TestTraceGuard(bool);

#[cfg(test)]
impl Drop for TestTraceGuard {
    fn drop(&mut self) {
        TEST_TRACE.with(|c| c.set(self.0));
    }
}

/// Forces [`tracing`] on and redirects `trace_shared_parts` to `std::io::sink()` on the
/// current thread for zero-allocation tracing tests.
#[cfg(test)]
pub(super) fn force_test_trace() -> TestTraceGuard {
    let prev = TEST_TRACE.with(|c| c.replace(true));
    TestTraceGuard(prev)
}

#[cfg(test)]
pub(super) fn test_trace_active() -> bool {
    TEST_TRACE.with(|c| c.get())
}

/// Whether the derivation trace is on, which `DLTRACE` in the environment turns on: each
/// conclusion a context derives, before normalization, goes to standard error as
/// `TR <context> <rule> [body] -> [head]`, the root as `R` and another context by the
/// address of its state, after a line `TR P <context> <id> [body] -> [head]` for each
/// clause processed, so that the conclusions between two such lines are the inferences
/// on the processed clause.
pub(super) fn tracing() -> bool {
    #[cfg(test)]
    if test_trace_active() {
        return true;
    }
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("DLTRACE").is_some())
}

/// Zero-allocation formatter for a context's name in the derivation trace.
pub(super) struct FmtCtx(usize, bool);

impl std::fmt::Display for FmtCtx {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.1 {
            f.write_str("R")
        } else {
            write!(f, "C{:x}", self.0 & 0xffffff)
        }
    }
}

#[inline]
pub(super) fn fmt_ctx(st: &State, root: bool) -> FmtCtx {
    FmtCtx(st as *const State as usize, root)
}

/// The context's name in the derivation trace.
pub(super) fn tr_ctx(st: &State, root: bool) -> String {
    fmt_ctx(st, root).to_string()
}

/// Drops from a product's list each premise whose side has every literal of another's: a
/// choice of it gives a conclusion that the other's choice subsumes. The sides are taken
/// shortest first, in their order among sides of one length, and each is compared with
/// the sides kept before it, first by a signature of its literals, then by a merge when
/// both sides are sorted without repeats, as the sides of [`fold`] and of stored clauses
/// are, and by a search of each literal otherwise.
fn prune(l: &mut Vec<Side>) {
    // the pruning that no meter reads, which item 1280's harness leaves out of its count
    #[cfg(test)]
    let _quiet = meter_probe::quiet();
    let done = prune_with(l, &mut |_| true);
    debug_assert!(done);
}

fn side_has_xy(lits: &Lits, inv: impl Fn(Role) -> Option<Role> + Copy, s: &Side) -> bool {
    s.0.iter()
        .chain(&s.1)
        .any(|&l| l.kind() != XL || !no_xy(lits.view(l, inv)))
}

fn prune_ground(l: &mut Vec<Side>, lits: &Lits, inv: impl Fn(Role) -> Option<Role> + Copy) {
    #[cfg(test)]
    let _quiet = meter_probe::quiet();
    let done = prune_with_xy(l, &mut |_| true, |s| side_has_xy(lits, inv, s));
    debug_assert!(done);
}

/// [`prune`], telling `read` of each comparison of two sides, of each literal that a
/// comparison steps over, and of the literals of each side that its signature and its
/// test of order read, false once read answers false, which leaves `l` with some of its
/// sides dropped and others not, for a caller that drops the inference.
pub(super) fn prune_with<F: FnMut(usize) -> bool>(l: &mut Vec<Side>, read: &mut F) -> bool {
    prune_with_xy(l, read, |_| false)
}

const _: () = assert!(std::mem::size_of::<(Side, u64, u64, u8)>() <= PRUNE_SCRATCH_ELEM);

fn prune_with_xy<F: FnMut(usize) -> bool, G: Fn(&Side) -> bool>(
    l: &mut Vec<Side>,
    read: &mut F,
    has_xy: G,
) -> bool {
    if l.len() < 2 {
        return true;
    }
    // the signature of a side and whether its literals are sorted without repeats, which
    // read each literal twice, once for its bit and once for its comparison with the
    // literal before it, `None` once read answers false
    let look = |x: &[Lit], read: &mut F| -> Option<(u64, bool)> {
        let (mut sig, mut strict) = (0u64, true);
        for (i, l) in x.iter().enumerate() {
            if !read(1) {
                return None;
            }
            #[cfg(test)]
            meter_probe::visit(1);
            sig |= l.sig_bit();
            if !read(1) {
                return None;
            }
            #[cfg(test)]
            meter_probe::visit(1);
            strict &= i == 0 || x[i - 1] < *l;
        }
        Some((sig, strict))
    };
    // whether `a` is within `b` (and may prune `b`), `None` once read answers false
    let within =
        |a: &(Side, u64, u64, u8), b: &(Side, u64, u64, u8), read: &mut F| -> Option<bool> {
            if !read(1) {
                return None;
            }
            if (b.3 & 2 != 0 && a.3 & 2 == 0) || a.1 & !b.1 != 0 || a.2 & !b.2 != 0 {
                return Some(false);
            }
            let ((a0, a1), (b0, b1)) = (&a.0, &b.0);
            if a.3 & 1 != 0 && b.3 & 1 != 0 {
                Some(
                    super::dl_clause::subset_with(a0, b0, read)?
                        && super::dl_clause::subset_with(a1, b1, read)?,
                )
            } else {
                Some(contained_with(a0, b0, read)? && contained_with(a1, b1, read)?)
            }
        };
    l.sort_by_key(|s| s.0.len() + s.1.len());
    let mut keep: Vec<(Side, u64, u64, u8)> = Vec::with_capacity(l.len());
    for s in l.drain(..) {
        let Some((s0, sorted0)) = look(&s.0, read) else {
            return false;
        };
        let Some((s1, sorted1)) = look(&s.1, read) else {
            return false;
        };
        let flags = u8::from(sorted0 && sorted1) | (u8::from(has_xy(&s)) << 1);
        let s = (s, s0, s1, flags);
        let mut inside = false;
        for k in &keep {
            match within(k, &s, read) {
                None => return false,
                Some(true) => {
                    inside = true;
                    break;
                }
                Some(false) => {}
            }
        }
        if !inside {
            keep.push(s);
        }
    }
    l.extend(keep.into_iter().map(|k| k.0));
    true
}

/// Whether every literal of `a` is in `b`, by a search of `b` for each, telling `read` of
/// each literal of `b` that a search reads, `None` once read answers false.
#[inline]
fn contained_with<F: FnMut(usize) -> bool>(a: &[Lit], b: &[Lit], read: &mut F) -> Option<bool> {
    for x in a {
        let mut found = false;
        for y in b {
            if !read(1) {
                return None;
            }
            if x == y {
                found = true;
                break;
            }
        }
        if !found {
            return Some(false);
        }
    }
    Some(true)
}

/// The choices of a product between two checks of the run's bounds.
const PRODUCT_POLL: usize = 256;

/// The most bytes of a product's record of its conclusions that may go uncharged when the
/// product ends between two checks of the bounds; a larger tail is charged at the end.
pub(super) const RECORD_SLACK: usize = 64 * 1024;

/// The most sides of one step of a product that [`fold`] keeps only where no other side
/// of the step has a subset of their literals, which costs a comparison of each side with
/// the sides kept before it.
const FOLD_PRUNE: usize = 4096;

/// Derives the conclusions of a product that is not ground (item 969): the union of one
/// premise from every list with `base`, list after list. Each step keeps the unions it
/// makes once, and, up to [`FOLD_PRUNE`] of them, only those that no other union of the
/// step contains. A union that contains another gives only conclusions that the other's
/// conclusions subsume, since the unions of both with the premises of the later lists
/// contain each other in the same way, and the store keeps no clause that another
/// subsumes. The products of the Pred rule on `ore_ont_14817` of ORE 2015 have up to a
/// million choices whose unions are a few thousand sets of literals, of which a few dozen
/// are least. Past [`FOLD_PRUNE`] unions of the steps before the last, each further one
/// counts as a derived conclusion for the run's bound, as each choice the product derives
/// does, and a last step past that many derives its unions as it makes them, so that a
/// bounded run does not build a wide product's steps unbounded. Each step's sets are charged to
/// the memory budget as they grow, and what a step drops is released when it ends. The
/// answer is whether the run goes on.
/// Target callback for [`drain`] / [`fold`], polymorphic over any [`Sink`] so internal RAII
/// reservation [`Guard`] wrappers pass through without locking the closure to one sink type.
pub(super) trait Deriver {
    fn derive<S: Sink>(&self, ix: &Index, st: &mut State, s: Side, out: &mut S);
    /// Whether what the deriver derived ends the inference, as the empty clause of the root
    /// of a rooted run does, which waits on the root's list and leaves nothing that the
    /// inference derives after it to matter (roadmap item 1260). The drain and its products
    /// then end without marking the context interrupted.
    #[inline]
    fn ended<S: Sink>(&self, _out: &S) -> bool {
        false
    }
}

struct ContextDerive;
impl Deriver for ContextDerive {
    #[inline]
    fn derive<S: Sink>(&self, ix: &Index, st: &mut State, s: Side, out: &mut S) {
        derive(ix, st, s, out);
    }
}

pub(super) struct RootDerive;
impl Deriver for RootDerive {
    #[inline]
    fn derive<S: Sink>(&self, ix: &Index, st: &mut State, s: Side, out: &mut S) {
        super::dl_root::derive(ix, st, s, out);
    }
    #[inline]
    fn ended<S: Sink>(&self, out: &S) -> bool {
        out.dl()
            .root_empty
            .load(std::sync::atomic::Ordering::Relaxed)
    }
}

#[cfg(test)]
pub(super) struct NoopDerive;
#[cfg(test)]
impl Deriver for NoopDerive {
    #[inline]
    fn derive<S: Sink>(&self, _ix: &Index, _st: &mut State, _s: Side, _out: &mut S) {}
}

/// The copy of an interned literal in both sides of a normalized union makes the
/// clause redundant. A bottom atom can disappear from the head before the
/// redundancy check. A top atom makes the head true. This bounded check also
/// applies to a product with no premise lists, whose union is its base.
fn tautological_rooted_union(ix: &Index, side: &Side, lits: &Lits) -> bool {
    let dx = dix(ix);
    side.1.iter().take(16).any(|&literal| {
        literal.kind() == XL
            && side.0.binary_search(&literal).is_ok()
            && !matches!(
                lits.view(literal, |role| dx.inv(ix, role)),
                XLit::Atom(BOTTOM, _)
            )
    })
}

#[cfg(test)]
thread_local! {
    static IN_TAUTOLOGY_SHADOW: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static TAUTOLOGY_CUTS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
pub(super) fn take_tautology_cuts() -> usize {
    TAUTOLOGY_CUTS.with(|c| c.replace(0))
}

#[cfg(test)]
fn shadow_tautological_union<D: Deriver>(
    ix: &Index,
    st: &mut State,
    side: &Side,
    run: &DlRun,
    deriver: &D,
) {
    struct Shadow<'a>(&'a DlRun);
    impl Sink for Shadow<'_> {
        fn send(&mut self, _: Ex, _: Concl) {
            panic!("a tautological product sent a conclusion");
        }
        fn me(&mut self, _: Concl) {
            panic!("a tautological product changed the context");
        }
        fn admit_dl(&mut self, _: usize) -> bool {
            panic!("a tautological product tried to grow retained state");
        }
        fn worked(&mut self, _: usize) {}
        fn dl(&self) -> &DlRun {
            self.0
        }
    }
    struct ShadowGuard(bool);
    impl Drop for ShadowGuard {
        fn drop(&mut self) {
            IN_TAUTOLOGY_SHADOW.with(|f| f.set(self.0));
        }
    }
    TAUTOLOGY_CUTS.with(|c| c.set(c.get().saturating_add(1)));
    let clauses = dl(st).map(|state| state.store.clauses.len());
    let root_work = run.root_work();
    let prev = IN_TAUTOLOGY_SHADOW.with(|f| f.replace(true));
    let _guard = ShadowGuard(prev);
    deriver.derive(ix, st, side.clone(), &mut Shadow(run));
    assert_eq!(dl(st).map(|state| state.store.clauses.len()), clauses);
    assert_eq!(run.root_work(), root_work);
}

#[cfg(test)]
thread_local! {
    static ROOTED_SUBSUMED_OVERRIDE: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

#[cfg(test)]
pub(super) fn with_rooted_subsumed<R>(on: bool, f: impl FnOnce() -> R) -> R {
    struct Reset(Option<bool>);
    impl Drop for Reset {
        fn drop(&mut self) {
            ROOTED_SUBSUMED_OVERRIDE.with(|c| c.set(self.0));
        }
    }
    let prev = ROOTED_SUBSUMED_OVERRIDE.with(|c| c.replace(Some(on)));
    let _reset = Reset(prev);
    f()
}

/// Whether a rooted non-counting run leaves out conclusions (and partial fold unions) that
/// a derivation-stable live clause of the context's store already subsumes (item 1435).
pub(super) fn rooted_subsumed_switch() -> bool {
    #[cfg(test)]
    if let Some(v) = ROOTED_SUBSUMED_OVERRIDE.with(|c| c.get()) {
        return v;
    }
    true
}

/// Whether item 1435's pre-derivation subsumption pruning is active in this context: rooted
/// non-counting run, switch enabled, context not already bottom, and (outside the root) not
/// currently taking a root fact whose arrival can upgrade provenance in place.
#[inline]
pub(super) fn rooted_subsumed_active<S: Sink + ?Sized>(
    ix: &Index,
    st: &State,
    root: bool,
    out: &S,
) -> bool {
    if st.bottom {
        return false;
    }
    let Some(dx) = ix.dl.as_deref() else {
        return false;
    };
    if dx.root.is_none() || dx.counting || !out.dl().rooted_subsumed {
        return false;
    }
    if root {
        !out.dl()
            .root_empty
            .load(std::sync::atomic::Ordering::Relaxed)
    } else {
        dl(st).is_some_and(|x| !x.taking_fact && x.taking_root_id.is_none())
    }
}

/// Subsumption-check reads of skipped conclusions billed as one unit of Tier D work
/// (item 1435): `8 * WORK_READS = 128`. Keeps fallback latency bounded on runaway ontologies
/// while removing repeated and subsumed conclusions from the work count.
pub(super) const SUBSUME_WORK_READS: usize = 8 * WORK_READS;

/// Accrues `reads` from a skipped subsumed candidate (or a cached `dead_t1` equality skip)
/// into the activation's carried remainder (`Sink::subsumed_reads`, falling back to `rem`
/// for synthetic sinks), billing one unit of Tier D work per [`SUBSUME_WORK_READS`] reads
/// (and counting root work when `root` is set), then polling `out.go_on()` when work is
/// billed. Returns `false` if the run stops.
#[inline]
pub(super) fn bill_subsumed_reads<S: Sink>(
    root: bool,
    reads: usize,
    out: &mut S,
    rem: &mut usize,
) -> bool {
    let added = reads.max(1);
    let total = match out.subsumed_reads() {
        Some(cell) => cell.get().saturating_add(added),
        None => rem.saturating_add(added),
    };
    let charge = total / SUBSUME_WORK_READS;
    let carry = total % SUBSUME_WORK_READS;
    match out.subsumed_reads() {
        Some(cell) => cell.set(carry),
        None => *rem = carry,
    }
    if charge > 0 {
        if root {
            out.dl().count_root(charge);
        }
        out.worked(charge);
        if !out.go_on() {
            return false;
        }
    }
    true
}

/// Whether `st`'s store holds a live non-marker clause `s` that stably subsumes the sorted,
/// deduplicated clause `(body, head)` in a rooted non-counting run (item 1435), so that
/// deriving `(body, head)` — or any extension of it by additional body/head literals — is
/// guaranteed to leave the stored clauses of every context unchanged.
///
/// Every candidate and literal comparison is read through `meter`, returning `None` once
/// `meter` stops on cancellation or run bounds. When a check skips a conclusion, its reads
/// accrue to the activation's carried remainder (`Sink::subsumed_reads`, falling back to
/// `rem` for synthetic sinks) and bill one unit of work per [`SUBSUME_WORK_READS`] reads,
/// polling `out.go_on()` whenever work is billed.
#[allow(clippy::too_many_arguments)]
pub(super) fn stably_subsumed_with<S: Sink>(
    ix: &Index,
    st: &State,
    root: bool,
    body: &[Lit],
    head: &[Lit],
    out: &mut S,
    meter: &Meter,
    rem: &mut usize,
) -> Option<bool> {
    if !rooted_subsumed_active(ix, st, root, out) {
        return Some(false);
    }
    if !meter.read(1, out) {
        return None;
    }
    let Some(x) = dl(st) else {
        return Some(false);
    };
    let mut sig = 0u64;
    meter.scan(body, out, |&l| {
        sig |= l.sig_bit();
        true
    })?;
    meter.scan(head, out, |&l| {
        sig |= l.sig_bit();
        true
    })?;
    let (hit, reads) = if root {
        x.store
            .subsumed_where_with(body, head, sig, meter, out, |s, _, _, _| {
                Some(!super::dl_root::is_marker(&s.c))
            })?
    } else {
        let dx = dix(ix);
        let promotes = promotes(dx, st);
        let cut = dx.order;
        let lits = &out.dl().lits;
        let inv = |r: Role| dx.inv(ix, r);
        x.store
            .subsumed_where_with(body, head, sig, meter, out, |s, m, o, r| {
                if super::dl_root::is_marker(&s.c) {
                    return Some(false);
                }
                for &l in s.c.body() {
                    if !m.read(1, o) {
                        return None;
                    }
                    *r += 1;
                    if l.kind() == X && (l.atom() == TOP || st.subs.contains(&l.atom())) {
                        return Some(false);
                    }
                }
                if cut {
                    for &l in s.c.head() {
                        if !m.read(1, o) {
                            return None;
                        }
                        *r += 1;
                        if l.kind() == X && !st.subs.contains(&l.atom()) {
                            for set in ix.disjoint_of(ix.head(l.atom())) {
                                if !m.read(1, o) {
                                    return None;
                                }
                                *r += 1;
                                if st.disj.get(set).is_some_and(|&member| member != l.atom()) {
                                    return Some(false);
                                }
                            }
                        }
                    }
                }
                if promotes && s.c.body().is_empty() && !(s.fact || s.from_root) {
                    let mut all_ground = true;
                    for &l in s.c.head() {
                        if !m.read(1, o) {
                            return None;
                        }
                        *r += 1;
                        if !(l.kind() == XL && no_xy(lits.view(l, inv))) {
                            all_ground = false;
                            break;
                        }
                    }
                    if all_ground {
                        return Some(false);
                    }
                }
                Some(true)
            })?
    };
    if hit && !bill_subsumed_reads(root, reads, out, rem) {
        return None;
    }
    Some(hit)
}

#[cfg(test)]
#[allow(clippy::too_many_arguments)]
fn fold<S: Sink, D: Deriver>(
    ix: &Index,
    st: &mut State,
    lists: &[Vec<Side>],
    base: Side,
    rule: &'static str,
    root: bool,
    trace: bool,
    out: &mut S,
    deriver: &D,
) -> bool {
    let sub_meter = Meter::checks();
    let mut sub_rem = 0usize;
    fold_with(
        ix,
        st,
        lists,
        base,
        rule,
        root,
        trace,
        &sub_meter,
        &mut sub_rem,
        out,
        deriver,
    )
}

#[allow(clippy::too_many_arguments)]
fn fold_with<S: Sink, D: Deriver>(
    ix: &Index,
    st: &mut State,
    lists: &[Vec<Side>],
    mut base: Side,
    rule: &'static str,
    root: bool,
    trace: bool,
    sub_meter: &Meter,
    sub_rem: &mut usize,
    out: &mut S,
    deriver: &D,
) -> bool {
    const SIDE: usize = std::mem::size_of::<Side>();
    const ENTRY: usize = std::mem::size_of::<(u64, usize)>();
    const PRUNE_ELEM: usize = std::mem::size_of::<(Side, u64, u64, bool)>();
    let norm = |s: &mut Side| {
        s.0.sort_unstable();
        s.0.dedup();
        s.1.sort_unstable();
        s.1.dedup();
    };
    let lits_bytes = |s: &Side| (s.0.capacity() + s.1.capacity()) * std::mem::size_of::<Lit>();
    norm(&mut base);
    let prune_tautologies =
        ix.dl.as_deref().is_some_and(|dx| dx.root.is_some()) && out.dl().weight_clause_heads;
    if prune_tautologies && lists.is_empty() && tautological_rooted_union(ix, &base, &out.dl().lits)
    {
        if out.stopped() {
            mark_interrupted(st);
            return false;
        }
        #[cfg(test)]
        shadow_tautological_union(ix, st, &base, out.dl(), deriver);
        st.dl_choices += 1;
        if st.dl_choices as usize >= PRODUCT_POLL {
            st.dl_choices = 0;
            if !out.go_on() {
                mark_interrupted(st);
                return false;
            }
        }
        return true;
    }
    if rooted_subsumed_active(ix, st, root, out) {
        match stably_subsumed_with(ix, st, root, &base.0, &base.1, out, sub_meter, sub_rem) {
            Some(true) => return true,
            Some(false) => {}
            None => {
                mark_interrupted(st);
                return false;
            }
        }
    }
    // Guard is declared before `acc` (and before every step's `seen`/`next`/`drained`) so
    // LIFO drop always frees the buffers before releasing their reservation, including on
    // panic unwind from a caller callback.
    let mut guard = Guard::new(out);
    if single_fits(lists) {
        return fold_single(
            ix,
            st,
            lists,
            base,
            rule,
            root,
            trace,
            prune_tautologies,
            sub_meter,
            sub_rem,
            &mut guard,
            deriver,
        );
    }
    let mut acc_lits = lits_bytes(&base);
    let init_need = SIDE.saturating_add(acc_lits);
    if !guard.ensure_admitted(init_need) {
        mark_interrupted(st);
        return false;
    }
    let mut acc: Vec<Side> = vec![base];
    let last = lists.len().saturating_sub(1);
    let mut built = 0usize;
    let mut streaming = false;
    for (i, l) in lists.iter().enumerate() {
        // When every union stays in `next` for this stage, compare through it and
        // store only its index. A last stage that can switch to streaming still
        // needs a copy it can compare against after the side has been emitted.
        let indexed = i < last || acc.len().saturating_mul(l.len()) <= FOLD_PRUNE;
        let elem = if indexed { ENTRY } else { SIDE };
        let mut indices: hashbrown::HashTable<(u64, usize)> = hashbrown::HashTable::new();
        let mut seen: FxHashSet<Side> = FxHashSet::default();
        let mut next: Vec<Side> = Vec::new();
        let mut seen_lits = 0usize;
        let mut next_lits = 0usize;
        let acc_live = acc.capacity() * SIDE + acc_lits;
        for a in &acc {
            for t in l {
                if guard.stopped() {
                    mark_interrupted(st);
                    return false;
                }
                let Some((cand_b, cand_h, cand_bytes)) = (|| {
                    let cb = a.0.len().checked_add(t.0.len())?;
                    let ch = a.1.len().checked_add(t.1.len())?;
                    let bytes = cb
                        .checked_add(ch)?
                        .checked_mul(std::mem::size_of::<Lit>())?;
                    Some((cb, ch, bytes))
                })() else {
                    guard.speculative_overflow();
                    mark_interrupted(st);
                    return false;
                };
                let seen_cap = if indexed {
                    indices.capacity()
                } else {
                    seen.capacity()
                };
                let seen_table = hash_table_bytes(seen_cap, elem);
                let next_live = next.capacity() * SIDE + next_lits;
                let Some(cand_peak) = acc_live
                    .checked_add(seen_table)
                    .and_then(|n| n.checked_add(seen_lits))
                    .and_then(|n| n.checked_add(next_live))
                    .and_then(|n| n.checked_add(cand_bytes))
                else {
                    guard.speculative_overflow();
                    mark_interrupted(st);
                    return false;
                };
                if !guard.ensure_admitted(cand_peak) {
                    mark_interrupted(st);
                    return false;
                }
                let mut body = Vec::with_capacity(cand_b);
                body.extend_from_slice(&a.0);
                body.extend_from_slice(&t.0);
                let mut head = Vec::with_capacity(cand_h);
                head.extend_from_slice(&a.1);
                head.extend_from_slice(&t.1);
                let mut s = (body, head);
                norm(&mut s);
                let tautology = prune_tautologies
                    && i == last
                    && tautological_rooted_union(ix, &s, &guard.dl().lits);
                #[cfg(test)]
                if tautology {
                    shadow_tautological_union(ix, st, &s, guard.dl(), deriver);
                }
                let subsumed = if !tautology && rooted_subsumed_active(ix, st, root, &guard) {
                    match stably_subsumed_with(
                        ix, st, root, &s.0, &s.1, &mut guard, sub_meter, sub_rem,
                    ) {
                        Some(hit) => hit,
                        None => {
                            mark_interrupted(st);
                            return false;
                        }
                    }
                } else {
                    false
                };
                let hash = if !tautology && !subsumed && indexed {
                    FxBuildHasher.hash_one(&s)
                } else {
                    0
                };
                let unique = !tautology
                    && !subsumed
                    && if indexed {
                        indices.find(hash, |&(_, at)| next[at] == s).is_none()
                    } else {
                        !seen.contains(&s)
                    };
                if unique {
                    let s_lits = lits_bytes(&s);
                    let cloned_lits = if indexed {
                        0
                    } else {
                        (s.0.len() + s.1.len()) * std::mem::size_of::<Lit>()
                    };
                    let seen_len = if indexed { indices.len() } else { seen.len() };
                    let seen_rehash = if seen_len >= seen_cap {
                        let Some(b) = next_hash_table_bytes(seen_cap, elem) else {
                            guard.speculative_overflow();
                            mark_interrupted(st);
                            return false;
                        };
                        b
                    } else {
                        0
                    };
                    let will_push_next = i < last || (!streaming && next.len() < FOLD_PRUNE);
                    let next_grow = if will_push_next && next.len() >= next.capacity() {
                        let Some(b) =
                            next_vec_cap(next.capacity(), SIDE).and_then(|c| c.checked_mul(SIDE))
                        else {
                            guard.speculative_overflow();
                            mark_interrupted(st);
                            return false;
                        };
                        b
                    } else {
                        0
                    };
                    // Pre-admit both the cloned union payload and any container growth
                    // (including rehash/doubling overlap) before cloning or inserting, even
                    // when `seen` and `next` have spare capacity. `seen` rehashes before
                    // `next` grows, so their temporary table/list buffers do not overlap.
                    let seen_after = if seen_rehash > 0 {
                        seen_rehash
                    } else {
                        seen_table
                    };
                    let Some(pair_lits) = s_lits.checked_add(cloned_lits) else {
                        guard.speculative_overflow();
                        mark_interrupted(st);
                        return false;
                    };
                    let Some(during_seen) = acc_live
                        .checked_add(seen_table)
                        .and_then(|n| n.checked_add(seen_rehash))
                        .and_then(|n| n.checked_add(seen_lits))
                        .and_then(|n| n.checked_add(next_live))
                        .and_then(|n| n.checked_add(pair_lits))
                    else {
                        guard.speculative_overflow();
                        mark_interrupted(st);
                        return false;
                    };
                    let Some(during_next) = acc_live
                        .checked_add(seen_after)
                        .and_then(|n| n.checked_add(seen_lits))
                        .and_then(|n| n.checked_add(next_live))
                        .and_then(|n| n.checked_add(next_grow))
                        .and_then(|n| n.checked_add(pair_lits))
                    else {
                        guard.speculative_overflow();
                        mark_interrupted(st);
                        return false;
                    };
                    if !guard.ensure_admitted(during_seen.max(during_next)) {
                        mark_interrupted(st);
                        return false;
                    }
                    if indexed {
                        indices.insert_unique(hash, (hash, next.len()), |&(hash, _)| hash);
                    } else {
                        let cloned = s.clone();
                        seen_lits += lits_bytes(&cloned);
                        seen.insert(cloned);
                    }
                    if i < last {
                        next.push(s);
                        next_lits += s_lits;
                        built += 1;
                        if built > FOLD_PRUNE {
                            guard.worked(1);
                        }
                    } else if streaming {
                        emit(ix, st, s, rule, root, trace, &mut guard, deriver);
                        if guard.stopped() {
                            mark_interrupted(st);
                            return false;
                        }
                        if deriver.ended(&guard) {
                            return true;
                        }
                    } else if next.len() >= FOLD_PRUNE {
                        // Switch to streaming before doubling `next` past FOLD_PRUNE: keep
                        // `drained` charged until every buffered union and `s` have been
                        // emitted and dropped, polling bounds periodically as the final
                        // emission loop does.
                        streaming = true;
                        let drained = std::mem::take(&mut next);
                        next_lits = 0;
                        for u in drained {
                            emit(ix, st, u, rule, root, trace, &mut guard, deriver);
                            if guard.stopped() {
                                mark_interrupted(st);
                                return false;
                            }
                            if deriver.ended(&guard) {
                                return true;
                            }
                            st.dl_choices += 1;
                            if st.dl_choices as usize >= PRODUCT_POLL {
                                st.dl_choices = 0;
                                if !guard.go_on() {
                                    mark_interrupted(st);
                                    return false;
                                }
                            }
                        }
                        emit(ix, st, s, rule, root, trace, &mut guard, deriver);
                        if guard.stopped() {
                            mark_interrupted(st);
                            return false;
                        }
                        if deriver.ended(&guard) {
                            return true;
                        }
                        let live_after = (acc.capacity() * SIDE + acc_lits)
                            + (hash_table_bytes(seen.capacity(), SIDE) + seen_lits);
                        guard.release_to(live_after);
                    } else {
                        next.push(s);
                        next_lits += s_lits;
                    }
                }
                st.dl_choices += 1;
                if st.dl_choices as usize >= PRODUCT_POLL {
                    st.dl_choices = 0;
                    let seen_cap = if indexed {
                        indices.capacity()
                    } else {
                        seen.capacity()
                    };
                    let live_now = acc_live
                        + hash_table_bytes(seen_cap, elem)
                        + seen_lits
                        + next.capacity() * SIDE
                        + next_lits;
                    let go = guard.ensure_admitted(live_now) && guard.go_on();
                    if !go {
                        mark_interrupted(st);
                        return false;
                    }
                }
            }
        }
        drop(indices);
        drop(seen);
        // Reserve `prune`'s temporary scratch before running `prune(&mut next)`: stable
        // `sort_by_key` uses up to `next.len() * SIDE` bytes and frees it before `keep`
        // allocates `next.len() * PRUNE_ELEM` bytes.
        // A subset of the same size would be equal, and the unions are distinct.
        if next.len() >= 2
            && next.len() <= FOLD_PRUNE
            && next[1..]
                .iter()
                .any(|s| s.0.len() + s.1.len() != next[0].0.len() + next[0].1.len())
        {
            let sort_bytes = next.len().saturating_mul(SIDE);
            let keep_bytes = next.len().saturating_mul(PRUNE_ELEM);
            let prune_scratch = sort_bytes.max(keep_bytes);
            let live_before_prune =
                (acc.capacity() * SIDE + acc_lits) + (next.capacity() * SIDE + next_lits);
            if !guard.ensure_admitted(live_before_prune.saturating_add(prune_scratch)) {
                mark_interrupted(st);
                return false;
            }
            prune(&mut next);
        }
        acc = next;
        acc_lits = acc.iter().map(lits_bytes).sum();
        let want = acc.capacity() * SIDE + acc_lits;
        guard.release_to(want);
        if want.saturating_sub(guard.bytes()) >= RECORD_SLACK && !guard.ensure_admitted(want) {
            mark_interrupted(st);
            return false;
        }
        if acc.is_empty() {
            break;
        }
    }
    let store_len_before = dl(st).map_or(0, |x| x.store.clauses.len());
    for s in acc {
        if dl(st).map_or(0, |x| x.store.clauses.len()) != store_len_before
            && rooted_subsumed_active(ix, st, root, &guard)
        {
            match stably_subsumed_with(ix, st, root, &s.0, &s.1, &mut guard, sub_meter, sub_rem) {
                Some(true) => continue,
                Some(false) => {}
                None => {
                    mark_interrupted(st);
                    return false;
                }
            }
        }
        emit(ix, st, s, rule, root, trace, &mut guard, deriver);
        if guard.stopped() {
            mark_interrupted(st);
            return false;
        }
        if deriver.ended(&guard) {
            return true;
        }
        st.dl_choices += 1;
        if st.dl_choices as usize >= PRODUCT_POLL {
            st.dl_choices = 0;
            if !guard.go_on() {
                mark_interrupted(st);
                return false;
            }
        }
    }
    // `acc` has been consumed and dropped; `guard` drops here and releases its reservation.
    true
}

/// Whether [`fold`] derives the product of `lists` with [`fold_single`]: every list holds
/// one premise, and the premises of the lists after the first hold at most
/// `size_of::<Side>()` bytes of literals. [`fold_single`] grows the base by every
/// premise before it removes repeats, so its peak is the base's buffers and the union's
/// length before deduplication. [`fold`]'s first step admits the base, a slot of its list
/// of sides and the union of the base with the first premise before it goes on, and the
/// bound on the later premises keeps the peak of [`fold_single`] within that admission.
/// A product whose later premises repeat many literals therefore takes [`fold`]'s steps,
/// which remove repeats after every list (item 712).
fn single_fits(lists: &[Vec<Side>]) -> bool {
    const SIDE: usize = std::mem::size_of::<Side>();
    if lists.len() > FOLD_PRUNE || !lists.iter().all(|l| l.len() == 1) {
        return false;
    }
    let mut later = 0usize;
    for l in lists.iter().skip(1) {
        let n = (l[0].0.len() + l[0].1.len()) * std::mem::size_of::<Lit>();
        later = match later.checked_add(n) {
            Some(b) if b <= SIDE => b,
            _ => return false,
        };
    }
    true
}

/// [`fold`] of a product whose lists each hold one premise (item 712), when
/// [`single_fits`] admits it. Such a product has one choice, the union of `base` with
/// every premise, which this builds in `base`'s own vectors, without the copies, the
/// record and the lists of [`fold`]'s steps. The conclusion is the one [`fold`] derives,
/// and the run's bounds are checked at the same choices, one for each list and one for
/// the conclusion. `guard` is charged with the vectors at their grown size, and with the
/// old buffers too while they grow, and a union that repeats literals is moved to buffers
/// of its length before the deriver takes it. The charge at entry is never below the slot that
/// [`fold`]'s entry charges, so that a product without literals still meets the bounds
/// that a nonzero charge checks, such as a stepped run's local bound on its work.
#[allow(clippy::too_many_arguments)]
fn fold_single<S: Sink, D: Deriver>(
    ix: &Index,
    st: &mut State,
    lists: &[Vec<Side>],
    mut base: Side,
    rule: &'static str,
    root: bool,
    trace: bool,
    prune_tautologies: bool,
    sub_meter: &Meter,
    sub_rem: &mut usize,
    guard: &mut Guard<'_, S>,
    deriver: &D,
) -> bool {
    const LIT: usize = std::mem::size_of::<Lit>();
    let held = |s: &Side| (s.0.capacity() + s.1.capacity()) * LIT;
    let Some((nb, nh, peak)) = (|| {
        let (nb, nh) = lists
            .iter()
            .try_fold((base.0.len(), base.1.len()), |(b, h), l| {
                Some((b.checked_add(l[0].0.len())?, h.checked_add(l[0].1.len())?))
            })?;
        let peak = nb
            .checked_add(nh)?
            .checked_mul(LIT)?
            .checked_add(held(&base))?
            .max(std::mem::size_of::<Side>());
        Some((nb, nh, peak))
    })() else {
        guard.speculative_overflow();
        mark_interrupted(st);
        return false;
    };
    if !guard.ensure_admitted(peak) {
        mark_interrupted(st);
        return false;
    }
    base.0.reserve_exact(nb - base.0.len());
    base.1.reserve_exact(nh - base.1.len());
    guard.release_to(held(&base));
    for l in lists {
        if guard.stopped() {
            mark_interrupted(st);
            return false;
        }
        base.0.extend_from_slice(&l[0].0);
        base.1.extend_from_slice(&l[0].1);
        st.dl_choices += 1;
        if st.dl_choices as usize >= PRODUCT_POLL {
            st.dl_choices = 0;
            if !guard.go_on() {
                mark_interrupted(st);
                return false;
            }
        }
    }
    base.0.sort_unstable();
    base.0.dedup();
    base.1.sort_unstable();
    base.1.dedup();
    if prune_tautologies && tautological_rooted_union(ix, &base, &guard.dl().lits) {
        if guard.stopped() {
            mark_interrupted(st);
            return false;
        }
        #[cfg(test)]
        shadow_tautological_union(ix, st, &base, guard.dl(), deriver);
        st.dl_choices += 1;
        if st.dl_choices as usize >= PRODUCT_POLL {
            st.dl_choices = 0;
            if !guard.go_on() {
                mark_interrupted(st);
                return false;
            }
        }
        return true;
    }
    if !lists.is_empty() && rooted_subsumed_active(ix, st, root, guard) {
        match stably_subsumed_with(ix, st, root, &base.0, &base.1, guard, sub_meter, sub_rem) {
            Some(true) => return true,
            Some(false) => {}
            None => {
                mark_interrupted(st);
                return false;
            }
        }
    }
    // a union that repeats literals moves to buffers of its length before delivery, as
    // fold's steps make each candidate from the union without repeats, so that the
    // conclusion's charge while the deriver stores it is no larger than fold's
    if base.0.len() < base.0.capacity() || base.1.len() < base.1.capacity() {
        let Some(need) = (base.0.len() + base.1.len())
            .checked_mul(LIT)
            .and_then(|n| n.checked_add(held(&base)))
        else {
            guard.speculative_overflow();
            mark_interrupted(st);
            return false;
        };
        if !guard.ensure_admitted(need) {
            mark_interrupted(st);
            return false;
        }
        base.0.shrink_to_fit();
        base.1.shrink_to_fit();
        guard.release_to(held(&base));
    }
    emit(ix, st, base, rule, root, trace, guard, deriver);
    if guard.stopped() {
        mark_interrupted(st);
        return false;
    }
    st.dl_choices += 1;
    if st.dl_choices as usize >= PRODUCT_POLL {
        st.dl_choices = 0;
        if !guard.go_on() {
            mark_interrupted(st);
            return false;
        }
    }
    true
}

/// Derives one conclusion of [`fold`], with its line of the derivation trace.
#[allow(clippy::too_many_arguments)]
fn emit<S: Sink, D: Deriver>(
    ix: &Index,
    st: &mut State,
    s: Side,
    rule: &'static str,
    root: bool,
    trace: bool,
    out: &mut S,
    deriver: &D,
) {
    if trace {
        let lits = &out.dl().lits;
        eprintln!(
            "TR {} {rule} {} -> {}",
            tr_ctx(st, root),
            tr(ix, lits, &s.0),
            tr(ix, lits, &s.1)
        );
    }
    deriver.derive(ix, st, s, out);
}

/// Derives what the rules found: the single conclusions, then each product's choices in
/// the order of their lists, the last list fastest. The run's bounds are checked after
/// every [`PRODUCT_POLL`] choices the context derives, counted across calls, and a stop of
/// the run, found there or made by another worker, leaves the rest of the inference undone
/// and marks the context's store interrupted, a store made for the mark if the context has
/// none, so that the dependency record of a partial answer counts the context as open.
pub(super) fn drain<S: Sink>(ix: &Index, st: &mut State, found: Found, out: &mut S) {
    drain_with_covered(ix, st, found, out, &ContextDerive, 0, None);
}

/// [`drain`], when `guard` already holds `guard.bytes()` of `found`'s `held_bytes()` (e.g.
/// pre-admitted inside `hyper_at`), so only the remaining delta is admitted here.
pub(super) fn drain_admitted<S: Sink>(
    ix: &Index,
    st: &mut State,
    found: Found,
    guard: &mut Guard<'_, S>,
) {
    let already = guard.bytes();
    drain_with_covered(ix, st, found, guard, &ContextDerive, already, None);
}

/// [`drain_admitted`], sharing the caller's read [`Meter`] so repeated flushes keep one
/// check cadence even on sinks without an activation read counter.
pub(super) fn drain_admitted_metered<S: Sink>(
    ix: &Index,
    st: &mut State,
    found: Found,
    meter: &Meter,
    guard: &mut Guard<'_, S>,
) {
    let already = guard.bytes();
    drain_with_covered(ix, st, found, guard, &ContextDerive, already, Some(meter));
}

/// [`drain`], with `deriver` adding each conclusion, which the root of a rooted run gives
/// its own.
#[cfg(test)]
#[inline(always)]
pub(super) fn drain_with<S: Sink, D: Deriver>(
    ix: &Index,
    st: &mut State,
    found: Found,
    out: &mut S,
    deriver: &D,
) {
    drain_with_covered(ix, st, found, out, deriver, 0, None);
}

/// Derives with `deriver` when `guard` already holds `guard.bytes()` of `found`'s `held_bytes()`.
#[inline(always)]
pub(super) fn drain_with_admitted<S: Sink, D: Deriver>(
    ix: &Index,
    st: &mut State,
    found: Found,
    guard: &mut Guard<'_, S>,
    deriver: &D,
) {
    let already = guard.bytes();
    drain_with_covered(ix, st, found, guard, deriver, already, None);
}

#[inline(always)]
fn drain_with_covered<S: Sink, D: Deriver>(
    ix: &Index,
    st: &mut State,
    found: Found,
    out: &mut S,
    deriver: &D,
    held_admitted: usize,
    shared_meter: Option<&Meter>,
) {
    debug_assert_eq!(found.extra_bytes, 0);
    if found.over {
        out.dl().exhaust_with(WorkStopGuard::ForcedExhaust);
        mark_interrupted(st);
        return;
    }
    let h = found.held_bytes().saturating_sub(held_admitted);
    // Declare `held_guard` before moving `found`'s collections into locals so LIFO drop
    // always frees both `one` and `prods` before releasing their reservation, including on
    // early stop or callback panic unwind during single-conclusion delivery.
    let mut held_guard = Guard::new(out);
    let Found {
        one, prods, root, ..
    } = found;
    if h > 0 {
        if !held_guard.admit_add(h) {
            mark_interrupted(st);
            return;
        }
    } else if held_guard.stopped() {
        mark_interrupted(st);
        return;
    }
    let trace = tracing();
    let local_meter = Meter::checks();
    let sub_meter = shared_meter.unwrap_or(&local_meter);
    let mut sub_rem = 0usize;
    for (mut c, rule) in one {
        if rooted_subsumed_active(ix, st, root, &held_guard) {
            c.0.sort_unstable();
            c.0.dedup();
            c.1.sort_unstable();
            c.1.dedup();
            match stably_subsumed_with(
                ix,
                st,
                root,
                &c.0,
                &c.1,
                &mut held_guard,
                sub_meter,
                &mut sub_rem,
            ) {
                Some(true) => continue,
                Some(false) => {}
                None => {
                    mark_interrupted(st);
                    return;
                }
            }
        }
        if trace {
            let lits = &held_guard.dl().lits;
            eprintln!(
                "TR {} {rule} {} -> {}",
                tr_ctx(st, root),
                tr(ix, lits, &c.0),
                tr(ix, lits, &c.1)
            );
        }
        deriver.derive(ix, st, c, &mut held_guard);
        if held_guard.stopped() {
            mark_interrupted(st);
            return;
        }
        if deriver.ended(&held_guard) {
            return;
        }
        st.dl_choices += 1;
        if st.dl_choices as usize >= PRODUCT_POLL {
            st.dl_choices = 0;
            if !held_guard.go_on() {
                mark_interrupted(st);
                return;
            }
        }
    }
    let dx = ix.dl.as_deref();
    let inv = |r: Role| dx.and_then(|d| d.inv(ix, r));
    for (lists, base, ground, rule) in prods {
        // the empty clause of the root ends the inference before its next product (item 1260)
        if deriver.ended(&held_guard) {
            return;
        }
        // a product past the run's limit on choices ends the run as its bound does, before
        // the product spends its work (roadmap item 1011)
        if held_guard.dl().too_wide(&lists) {
            #[cfg(test)]
            super::admission_test::hit(super::admission_test::Point::DlWidthStop);
            held_guard.dl().exhaust_with(WorkStopGuard::WidthExhausted);
            mark_interrupted(st);
            return;
        }
        if !ground {
            if !fold_with(
                ix,
                st,
                &lists,
                base,
                rule,
                root,
                trace,
                sub_meter,
                &mut sub_rem,
                &mut held_guard,
                deriver,
            ) {
                return;
            }
            continue;
        }
        // Declare `guard` before `at` and `seen` so LIFO drop always frees the hash table
        // and index vector before releasing their reservation, including on panic unwind.
        let mut guard = Guard::new(&mut held_guard);
        let Some(at_bytes) = lists.len().checked_mul(std::mem::size_of::<usize>()) else {
            guard.speculative_overflow();
            mark_interrupted(st);
            return;
        };
        if at_bytes > 0 && !guard.ensure_admitted(at_bytes) {
            mark_interrupted(st);
            return;
        }
        let mut at = vec![0usize; lists.len()];
        // two choices whose premises share their literals merge to one conclusion, as
        // when one role premise fits two places of a Pred body or two needs share their
        // premise lists, and the product derives each conclusion once. Its record of the
        // conclusions, kept or redundant, lives until the product ends, so it is charged
        // to the memory budget as it grows and released after `seen` drops, and a
        // conclusion the ground restriction rejects is not recorded.
        let mut seen: FxHashSet<(Vec<Lit>, Vec<Lit>)> = FxHashSet::default();
        let key_size = std::mem::size_of::<(Vec<Lit>, Vec<Lit>)>();
        let mut seen_lits = 0usize;
        // item 1232: up to GROUND_PRUNE fresh choices wait here, so that a choice that
        // contains another is not derived, and their payload stays charged until then. A
        // context that promotes derives each choice as it comes, since it may send a
        // smaller choice's conclusion to the root without storing it, and nothing derives
        // between here and the wait's end, so the test holds for the whole wait
        let mut held: Vec<Side> = Vec::new();
        let mut held_lits = 0usize;
        let mut streamed = !ground_prune() || dx.is_some_and(|d| promotes(d, st));
        let side_size = std::mem::size_of::<Side>();
        'choices: loop {
            if guard.stopped() {
                mark_interrupted(st);
                return;
            }
            let Some((cand_b, cand_h, cand_bytes)) = (|| {
                let mut cb = base.0.len();
                let mut ch = base.1.len();
                for (l, &i) in lists.iter().zip(&at) {
                    cb = cb.checked_add(l[i].0.len())?;
                    ch = ch.checked_add(l[i].1.len())?;
                }
                let bytes = cb
                    .checked_add(ch)?
                    .checked_mul(std::mem::size_of::<Lit>())?;
                Some((cb, ch, bytes))
            })() else {
                guard.speculative_overflow();
                mark_interrupted(st);
                return;
            };
            let seen_table = hash_table_bytes(seen.capacity(), key_size);
            let Some(held_live) = held
                .capacity()
                .checked_mul(side_size)
                .and_then(|n| n.checked_add(held_lits))
            else {
                guard.speculative_overflow();
                mark_interrupted(st);
                return;
            };
            let Some(cand_need) = at_bytes
                .checked_add(seen_table)
                .and_then(|n| n.checked_add(seen_lits))
                .and_then(|n| n.checked_add(held_live))
                .and_then(|n| n.checked_add(cand_bytes))
            else {
                guard.speculative_overflow();
                mark_interrupted(st);
                return;
            };
            if !guard.ensure_admitted(cand_need) {
                mark_interrupted(st);
                return;
            }
            let mut body = Vec::with_capacity(cand_b);
            body.extend_from_slice(&base.0);
            let mut head = Vec::with_capacity(cand_h);
            head.extend_from_slice(&base.1);
            for (l, &i) in lists.iter().zip(&at) {
                body.extend_from_slice(&l[i].0);
                head.extend_from_slice(&l[i].1);
            }
            let mut s = (body, head);
            let mut fresh = !ground || !restricted(&guard.dl().lits, inv, &s);
            if fresh {
                s.0.sort_unstable();
                s.0.dedup();
                s.1.sort_unstable();
                s.1.dedup();
                if rooted_subsumed_active(ix, st, root, &guard) {
                    match stably_subsumed_with(
                        ix,
                        st,
                        root,
                        &s.0,
                        &s.1,
                        &mut guard,
                        sub_meter,
                        &mut sub_rem,
                    ) {
                        Some(true) => fresh = false,
                        Some(false) => {}
                        None => {
                            mark_interrupted(st);
                            return;
                        }
                    }
                }
            }
            if fresh {
                if !seen.contains(&s) {
                    let Some((s_lits, key_lits)) = side_cap_checked(&s).zip(
                        s.0.len()
                            .checked_add(s.1.len())
                            .and_then(|n| n.checked_mul(std::mem::size_of::<Lit>())),
                    ) else {
                        guard.speculative_overflow();
                        mark_interrupted(st);
                        return;
                    };
                    let next_table = if seen.len() >= seen.capacity() {
                        let Some(b) = next_hash_table_bytes(seen.capacity(), key_size) else {
                            guard.speculative_overflow();
                            mark_interrupted(st);
                            return;
                        };
                        b
                    } else {
                        0
                    };
                    // Pre-admit both the retained key payload and any rehash table overlap
                    // unconditionally, even when `seen` has spare capacity.
                    let Some(need) = at_bytes
                        .checked_add(seen_table)
                        .and_then(|n| n.checked_add(next_table))
                        .and_then(|n| n.checked_add(seen_lits))
                        .and_then(|n| n.checked_add(held_live))
                        .and_then(|n| n.checked_add(s_lits))
                        .and_then(|n| n.checked_add(key_lits))
                    else {
                        guard.speculative_overflow();
                        mark_interrupted(st);
                        return;
                    };
                    if !guard.ensure_admitted(need) {
                        mark_interrupted(st);
                        return;
                    }
                    let key = s.clone();
                    let Some(next_lits) =
                        side_cap_checked(&key).and_then(|b| seen_lits.checked_add(b))
                    else {
                        guard.speculative_overflow();
                        mark_interrupted(st);
                        return;
                    };
                    seen.insert(key);
                    seen_lits = next_lits;
                } else {
                    fresh = false;
                }
            }
            if fresh && !streamed && held.len() < GROUND_PRUNE {
                let Some(s_lits) = side_cap_checked(&s) else {
                    guard.speculative_overflow();
                    mark_interrupted(st);
                    return;
                };
                let Some(next_held_lits) = held_lits.checked_add(s_lits) else {
                    guard.speculative_overflow();
                    mark_interrupted(st);
                    return;
                };
                if held.len() == held.capacity() {
                    let Some(cap) = next_vec_cap(held.capacity(), side_size) else {
                        guard.speculative_overflow();
                        mark_interrupted(st);
                        return;
                    };
                    // the old and new buffers overlap while the vector moves
                    let Some(peak) = cap
                        .checked_mul(side_size)
                        .and_then(|n| n.checked_add(at_bytes))
                        .and_then(|n| n.checked_add(hash_table_bytes(seen.capacity(), key_size)))
                        .and_then(|n| n.checked_add(seen_lits))
                        .and_then(|n| n.checked_add(held_live))
                        .and_then(|n| n.checked_add(s_lits))
                    else {
                        guard.speculative_overflow();
                        mark_interrupted(st);
                        return;
                    };
                    if !guard.ensure_admitted(peak) {
                        mark_interrupted(st);
                        return;
                    }
                    let Some(more) = cap.checked_sub(held.len()) else {
                        guard.speculative_overflow();
                        mark_interrupted(st);
                        return;
                    };
                    held.reserve_exact(more);
                }
                held.push(s);
                held_lits = next_held_lits;
            } else if fresh {
                if !streamed {
                    // past GROUND_PRUNE choices the product derives the rest as it makes
                    // them, as fold does, after the least of those that waited
                    streamed = true;
                    // the choice in hand stays live beside the record while the least derive,
                    // and the buffer is freed after them
                    let Some(live) = side_cap_checked(&s).and_then(|s_bytes| {
                        at_bytes
                            .checked_add(hash_table_bytes(seen.capacity(), key_size))?
                            .checked_add(seen_lits)?
                            .checked_add(s_bytes)
                    }) else {
                        guard.speculative_overflow();
                        mark_interrupted(st);
                        return;
                    };
                    if !derive_least(
                        ix,
                        st,
                        &mut held,
                        &mut held_lits,
                        live,
                        root,
                        rule,
                        trace,
                        &mut guard,
                        deriver,
                    ) {
                        return;
                    }
                }
                if trace {
                    let lits = &guard.dl().lits;
                    eprintln!(
                        "TR {} {rule} {} -> {}",
                        tr_ctx(st, root),
                        tr(ix, lits, &s.0),
                        tr(ix, lits, &s.1)
                    );
                }
                deriver.derive(ix, st, s, &mut guard);
                if guard.stopped() {
                    mark_interrupted(st);
                    return;
                }
                // `seen` and `at` drop before `guard`, as at the product's end
                if deriver.ended(&guard) {
                    return;
                }
            }
            st.dl_choices += 1;
            if st.dl_choices as usize >= PRODUCT_POLL {
                st.dl_choices = 0;
                let Some(live) = held
                    .capacity()
                    .checked_mul(side_size)
                    .and_then(|n| n.checked_add(at_bytes))
                    .and_then(|n| n.checked_add(hash_table_bytes(seen.capacity(), key_size)))
                    .and_then(|n| n.checked_add(seen_lits))
                    .and_then(|n| n.checked_add(held_lits))
                else {
                    guard.speculative_overflow();
                    mark_interrupted(st);
                    return;
                };
                let go = if live > guard.bytes() {
                    guard.ensure_reserved(live)
                } else {
                    guard.go_on()
                };
                if !go {
                    // the stop can come after the last choice, and the mark then only
                    // keeps the context open
                    mark_interrupted(st);
                    return;
                }
            }
            let mut k = lists.len();
            loop {
                if k == 0 {
                    break 'choices;
                }
                k -= 1;
                at[k] += 1;
                if at[k] < lists[k].len() {
                    break;
                }
                at[k] = 0;
            }
        }
        if !held.is_empty() {
            let Some(live) = at_bytes
                .checked_add(hash_table_bytes(seen.capacity(), key_size))
                .and_then(|n| n.checked_add(seen_lits))
            else {
                guard.speculative_overflow();
                mark_interrupted(st);
                return;
            };
            if !derive_least(
                ix,
                st,
                &mut held,
                &mut held_lits,
                live,
                root,
                rule,
                trace,
                &mut guard,
                deriver,
            ) {
                return;
            }
        }
        drop(held);
        let Some(live) = at_bytes
            .checked_add(hash_table_bytes(seen.capacity(), key_size))
            .and_then(|n| n.checked_add(seen_lits))
        else {
            guard.speculative_overflow();
            mark_interrupted(st);
            return;
        };
        if live.saturating_sub(guard.bytes()) >= RECORD_SLACK && !guard.ensure_reserved(live) {
            mark_interrupted(st);
            return;
        }
        // `seen` and `at` drop here, before `guard` drops and releases its reservation.
    }
}

/// The most fresh choices of a ground product that wait for [`derive_least`], item 1232.
const GROUND_PRUNE: usize = FOLD_PRUNE;

/// Whether a ground product derives only the least of its fresh choices (item 1232).
/// Tests can compare the result with the full product.
pub(super) fn ground_prune() -> bool {
    #[cfg(test)]
    if let Some(on) = GROUND_PRUNE_TEST.with(|c| c.get()) {
        return on;
    }
    true
}

#[cfg(test)]
thread_local! {
    static GROUND_PRUNE_TEST: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

#[cfg(test)]
pub(super) fn with_ground_prune_override<R>(on: bool, f: impl FnOnce() -> R) -> R {
    struct Reset(Option<bool>);
    impl Drop for Reset {
        fn drop(&mut self) {
            GROUND_PRUNE_TEST.with(|c| c.set(self.0));
        }
    }
    let prev = GROUND_PRUNE_TEST.with(|c| c.replace(Some(on)));
    let _reset = Reset(prev);
    f()
}

/// Derives the fresh choices of a ground product that wait in `held`, item 1232, leaving
/// out each that contains another with fewer literals. The choices are sorted without
/// repeats, none is left out by the restriction on ground inferences, and the least of
/// them are derived, so a choice left out contains a conclusion that the context derives
/// in the same batch. Whatever makes that conclusion redundant in [`derive`], a literal
/// that holds, a tautology or a stored clause that subsumes it, makes the larger choice
/// redundant too, and a stored conclusion subsumes it. A hypothetical successor with an
/// empty core sends a conclusion to the root instead of storing it when simplification
/// leaves it an empty body and constants alone, so a context that [`promotes`] derives
/// every choice as the product makes it and never calls this.
///
/// `live` is what the product holds beside `held`, and `held_lits` the bytes of the
/// waiting choices' literals. The order and the flags of the comparison are charged
/// before they are made, and the comparison polls the run's bounds. Once it ends, its
/// scratch and the choices it left out are given back, and each choice's literals are
/// given back once it is derived. At the end the buffer is freed and the product holds
/// `live` alone. The answer is whether the run goes on.
#[allow(clippy::too_many_arguments)]
fn derive_least<S: Sink, D: Deriver>(
    ix: &Index,
    st: &mut State,
    held: &mut Vec<Side>,
    held_lits: &mut usize,
    live: usize,
    root: bool,
    rule: &'static str,
    trace: bool,
    guard: &mut Guard<'_, S>,
    deriver: &D,
) -> bool {
    const KEEP: usize = std::mem::size_of::<(usize, u64, u64)>();
    let n = held.len();
    let Some(base) = held
        .capacity()
        .checked_mul(std::mem::size_of::<Side>())
        .and_then(|b| b.checked_add(live))
    else {
        guard.speculative_overflow();
        mark_interrupted(st);
        return false;
    };
    if n >= 2 {
        // the order of the sides and the stable sort's buffer, which is at most as long,
        // and a flag of each side for whether it is left out
        let Some(need) = n
            .checked_mul(2 * KEEP)
            .and_then(|b| b.checked_add(n))
            .and_then(|b| b.checked_add(base))
            .and_then(|b| b.checked_add(*held_lits))
        else {
            guard.speculative_overflow();
            mark_interrupted(st);
            return false;
        };
        if !guard.ensure_admitted(need) {
            mark_interrupted(st);
            return false;
        }
        // the comparison's reads check the run's bounds on the meter's cadence, which the
        // activation's sink keeps across products when it has one, and charge nothing
        let meter = Meter::checks();
        let kept = least(held, &mut |k| meter.read(k, &*guard) && !guard.stopped());
        if !kept {
            mark_interrupted(st);
            return false;
        }
        // the scratch is gone and the choices left out have dropped
        let Some(lits) = held
            .iter()
            .try_fold(0usize, |t, s| t.checked_add(side_cap_checked(s)?))
        else {
            guard.speculative_overflow();
            mark_interrupted(st);
            return false;
        };
        *held_lits = lits;
        if let Some(rest) = base.checked_add(*held_lits) {
            guard.release_to(rest);
        }
    }
    for s in held.drain(..) {
        let s_lits = side_cap_checked(&s);
        if trace {
            let lits = &guard.dl().lits;
            eprintln!(
                "TR {} {rule} {} -> {}",
                tr_ctx(st, root),
                tr(ix, lits, &s.0),
                tr(ix, lits, &s.1)
            );
        }
        deriver.derive(ix, st, s, guard);
        if guard.stopped() {
            mark_interrupted(st);
            return false;
        }
        // the derived choice's literals are no longer the product's, and a count that does
        // not fit keeps the charge as it is
        if let Some(rest) = s_lits
            .and_then(|b| held_lits.checked_sub(b))
            .inspect(|&r| *held_lits = r)
            .and_then(|r| base.checked_add(r))
        {
            guard.release_to(rest);
        }
        st.dl_choices += 1;
        if st.dl_choices as usize >= PRODUCT_POLL {
            st.dl_choices = 0;
            if !guard.go_on() {
                mark_interrupted(st);
                return false;
            }
        }
    }
    *held_lits = 0;
    *held = Vec::new();
    guard.release_to(live);
    true
}

/// The bytes of a side's literal vectors, as their capacities hold them, or `None` when the
/// count does not fit: the checked [`side_cap_bytes`].
fn side_cap_checked(s: &Side) -> Option<usize> {
    s.0.capacity()
        .checked_add(s.1.capacity())?
        .checked_mul(std::mem::size_of::<Lit>())
}

/// Keeps in `l` the sides that contain no side with fewer literals, item 1232, in their
/// order. Every side is sorted without repeats. `read` hears of each literal of each side
/// as its signature visits it, of the sides before they are sorted, of each comparison and
/// of each literal a comparison steps over, and false from it leaves `l` unchanged and
/// answers false.
pub(super) fn least<F: FnMut(usize) -> bool>(l: &mut Vec<Side>, read: &mut F) -> bool {
    // the signatures read each literal of each side as they visit it, so that a side wider
    // than the reads between two checks meets the checks inside it, and the sort reads the
    // order
    let mut sig = |x: &[Lit]| {
        let mut b = 0u64;
        for l in x {
            if !read(1) {
                return None;
            }
            b |= l.sig_bit();
        }
        Some(b)
    };
    let mut order: Vec<(usize, u64, u64)> = Vec::with_capacity(l.len());
    for (i, s) in l.iter().enumerate() {
        let (Some(bs), Some(hs)) = (sig(&s.0), sig(&s.1)) else {
            return false;
        };
        order.push((i, bs, hs));
    }
    if !read(order.len()) {
        return false;
    }
    order.sort_by_key(|&(i, ..)| l[i].0.len() + l[i].1.len());
    let mut out = vec![false; l.len()];
    for a in 0..order.len() {
        let (i, bs, hs) = order[a];
        let size = l[i].0.len() + l[i].1.len();
        for &(j, cbs, chs) in &order[..a] {
            if !read(1) {
                return false;
            }
            let other = &l[j];
            if out[j] || other.0.len() + other.1.len() >= size {
                continue;
            }
            if cbs & !bs != 0 || chs & !hs != 0 {
                continue;
            }
            let Some(b) = super::dl_clause::subset_with(&other.0, &l[i].0, read) else {
                return false;
            };
            if !b {
                continue;
            }
            let Some(h) = super::dl_clause::subset_with(&other.1, &l[i].1, read) else {
                return false;
            };
            if h {
                out[i] = true;
                break;
            }
        }
    }
    let mut k = 0;
    l.retain(|_| {
        k += 1;
        !out[k - 1]
    });
    true
}

struct FmtTerm(RTerm);

impl std::fmt::Display for FmtTerm {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.0 {
            RTerm::Fx(e) => write!(f, "f{e}(x)"),
            RTerm::Fc(e, u) => write!(f, "f{e}({u})"),
            RTerm::C(u) => write!(f, "{u}"),
            RTerm::X => f.write_str("x"),
            RTerm::Y => f.write_str("y"),
        }
    }
}

/// Formats one literal directly into `f` without heap allocation, matching [`tr`].
pub(super) fn write_lit(
    f: &mut std::fmt::Formatter<'_>,
    ix: &Index,
    lits: &Lits,
    l: Lit,
) -> std::fmt::Result {
    use super::dl_clause::XLit;
    let dx = dix(ix);
    let inv = |r| dx.inv(ix, r);
    match lits.view(l, inv) {
        XLit::Atom(a, b) => write!(f, "{:?}#{a}({})", ix.head(a).node, FmtTerm(b)),
        XLit::Role(r, a, b) => write!(f, "r{r}({}, {})", FmtTerm(a), FmtTerm(b)),
        XLit::Eq(a, b) => write!(f, "{} = {}", FmtTerm(a), FmtTerm(b)),
        XLit::Ne(a, b) => write!(f, "{} != {}", FmtTerm(a), FmtTerm(b)),
    }
}

struct FmtOneLit<'a>(&'a Index, &'a Lits, Lit);

impl std::fmt::Display for FmtOneLit<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write_lit(f, self.0, self.1, self.2)
    }
}

/// The literals `ls` for the derivation trace, with each atom's node in place of its id.
pub(super) fn tr(ix: &Index, lits: &Lits, ls: &[Lit]) -> String {
    use std::fmt::Write as _;
    let mut out = String::from("[");
    for (i, &l) in ls.iter().enumerate() {
        if i > 0 {
            out.push_str(", ");
        }
        let _ = write!(out, "{}", FmtOneLit(ix, lits, l));
    }
    out.push(']');
    out
}

/// Visits each universal restriction `(t, c)` that `d` stands for (`d ⊑ ∀t.c`) without
/// allocating a temporary vector, stopping early if `f` returns `false`.
pub(super) fn for_each_all(ix: &Index, d: Ex, mut f: impl FnMut(Role, Ex) -> bool) -> bool {
    universal_rows(ix, d).all(|(r, c)| f(r, c))
}

/// The direct universal and the inverse transitions of negative existential restrictions.
fn universal_rows(ix: &Index, d: Ex) -> impl Iterator<Item = (Role, Ex)> + '_ {
    let h = ix.head(d);
    let direct = match h.node {
        Node::Forall(r, c) => Some((r, c)),
        _ => None,
    };
    direct.into_iter().chain(
        ix.exist_of(h)
            .iter()
            .filter_map(|&(s, x)| ix.roles.inv(s).map(|inverse| (inverse, x))),
    )
}

pub(super) fn alls(ix: &Index, d: Ex, out: &mut Vec<(Role, Ex)>) {
    out.clear();
    out.extend(universal_rows(ix, d));
}

/// Whether a head holds both `s ≈ t` and `s ≉ t`.
fn equality_tautology(head: &[Lit]) -> bool {
    head.iter().any(|l| {
        l.kind() == EQ
            && head
                .iter()
                .any(|m| m.kind() == NE && m.fun() == l.fun() && m.atom() == l.atom())
    })
}

/// Remove false role loops from the head before maximality, or discard the clause
/// when it has one in the body. Compaction reuses the admitted head buffer.
pub(super) fn simplify_irreflexive<S: Sink>(
    ix: &Index,
    st: &mut State,
    body: &[Lit],
    head: &mut Vec<Lit>,
    out: &S,
) -> bool {
    use super::dl_clause::XLit;

    let dx = dix(ix);
    if dx.irreflexive.is_empty() {
        return true;
    }
    let inv = |r| dx.inv(ix, r);
    let is_loop = |l: Lit| {
        l.kind() == XL
            && matches!(
                out.dl().lits.view(l, inv),
                XLit::Role(r, a, b) if a == b && dx.is_irreflexive(r)
            )
    };
    let meter = Meter::checks();
    match meter.scan(body, out, |&l| !is_loop(l)) {
        Some(true) => {}
        Some(false) => return false,
        None => {
            mark_interrupted(st);
            return false;
        }
    }
    let mut read = 0;
    let mut keep = 0;
    while read < head.len() {
        let Some(span) = meter.span(head.len() - read, out) else {
            mark_interrupted(st);
            return false;
        };
        for pos in read..read + span {
            let l = head[pos];
            if !is_loop(l) {
                head[keep] = l;
                keep += 1;
            }
        }
        read += span;
    }
    head.truncate(keep);
    true
}

/// Simplifies a ground comparison using disjoint singleton classes. The DL index
/// lists nominal expressions in individual-id order, with possible holes. Auxiliary
/// constants have no nominal expression and distinct ids alone imply nothing.
pub(super) fn declared_comparison<S: Sink>(
    ix: &Index,
    lit: XLit,
    meter: &Meter,
    out: &mut S,
) -> Option<bool> {
    let (equal, a, b) = match lit {
        XLit::Eq(RTerm::C(a), RTerm::C(b)) => (true, a, b),
        XLit::Ne(RTerm::C(a), RTerm::C(b)) => (false, a, b),
        _ => return None,
    };
    let nominal = |id| {
        ix.nominals
            .binary_search_by_key(&id, |&ex| match ix.head(ex).node {
                Node::Nominal(k) => k,
                _ => unreachable!("nominal index"),
            })
            .ok()
            .map(|i| ix.nominals[i])
    };
    if a == b {
        return Some(equal);
    }
    let sets = ix.disjoint(nominal(a)?);
    if sets.is_empty() {
        return None;
    }
    // Index::build groups each expression's set ids in increasing order.
    for set in ix.disjoint(nominal(b)?) {
        if !meter.read_mut(1, out) {
            return None;
        }
        if sets.binary_search(set).is_ok() {
            return Some(!equal);
        }
    }
    None
}

/// Drops false literals from a rooted head in place. A true literal or an
/// interrupted scan discards the whole inference. Ordinary contexts have already
/// simplified their non-interned literals using local subsumers.
pub(super) fn simplify_rooted_head<S: Sink>(
    ix: &Index,
    st: &mut State,
    head: &mut Vec<Lit>,
    at_root: bool,
    out: &mut S,
) -> bool {
    let dx = dix(ix);
    let meter = Meter::new(Bill::Work);
    let mut keep = 0;
    let mut needed = true;
    for i in 0..head.len() {
        let l = head[i];
        if at_root || l.kind() == XL {
            let v = out.dl().lits.view(l, |r| dx.inv(ix, r));
            let truth = match v {
                XLit::Atom(TOP, _) => Some(true),
                XLit::Atom(BOTTOM, _) => Some(false),
                _ => declared_comparison(ix, v, &meter, out),
            };
            if meter.stopped() {
                mark_interrupted(st);
                needed = false;
                break;
            }
            match truth {
                Some(true) => {
                    needed = false;
                    break;
                }
                Some(false) => continue,
                None => {}
            }
        }
        head[keep] = l;
        keep += 1;
    }
    if meter.unbilled.get() >= WORK_READS {
        meter.end(out);
        if !out.go_on() {
            mark_interrupted(st);
            return false;
        }
    }
    head.truncate(keep);
    needed
}

#[cfg(test)]
thread_local! {
    static GROUND_TRUTHS_TEST: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

/// Runs `f` with [`ground_truths`] forced on or off on the current thread, for the
/// comparisons of the tests.
#[cfg(test)]
pub(crate) fn with_ground_truths<R>(on: bool, f: impl FnOnce() -> R) -> R {
    struct Reset(Option<bool>);
    impl Drop for Reset {
        fn drop(&mut self) {
            GROUND_TRUTHS_TEST.with(|c| c.set(self.0));
        }
    }
    let prev = GROUND_TRUTHS_TEST.with(|c| c.replace(Some(on)));
    let _reset = Reset(prev);
    f()
}

/// Whether [`derive`] reads a constant's own singleton class as a unit and leaves out
/// the ground atoms that the context's units decide (F24, item 1705).
#[inline]
pub(super) fn ground_truths() -> bool {
    #[cfg(test)]
    if let Some(v) = GROUND_TRUTHS_TEST.with(|c| c.get()) {
        return v;
    }
    true
}

/// The conjunctions and told subsumers that [`ground_reduce`] opens below one atom.
const GROUND_REDUCE_DEPTH: u8 = 8;

/// What the context's units make of a ground atom, for [`ground_reduce`].
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Reduced {
    /// The atom follows from the context's units.
    Held,
    /// The atom and the units together say exactly what the atom of this expression at
    /// the same constant says. It is the atom's own expression when nothing shortens it.
    /// The choice reads the context's own premises and never whether the run's shared
    /// literal interner holds the shorter atom, which the schedule of the workers decides.
    To(Ex),
}

/// Whether the rules read the expression `e` only through its told subsumers and, for
/// an intersection, its operands: it is in no negative intersection, no disjointness
/// set and no clause body, fills no negative existential restriction, and no counting
/// rule reads its atoms in a clause that is no unit.
fn told_only(ix: &Index, dx: &DlIx, e: Ex) -> bool {
    let h = ix.head(e);
    ix.conj_of(h).is_empty()
        && ix.exist_of(h).is_empty()
        && ix.disjoint_of(h).is_empty()
        && !dx.by_body.contains_key(&e)
        && !dx.ne_of.contains_key(&e)
        && !dx.quals_of.contains_key(&e)
        && dx.self_atoms.binary_search(&e).is_err()
}

/// Reads the ground atom `e(u)` of a clause that is no unit against the live units of
/// the context (F24, item 1705). A constant is in its own singleton class and a unit
/// of the store holds. An intersection that the rules read only through its operands
/// holds when both operands hold, and says what one operand says when the other holds.
/// The atom of an existential restriction with no positive occurrence is a defined name
/// that only a link derives, and Hyper at a constant makes no successor for it. When
/// the rules read it only through its told subsumers, it holds once they all hold, and
/// says what its one open subsumer says. Each rewriting replaces a literal by one that
/// follows from it, and every inference on the replaced literal concludes the new one
/// or a literal that holds.
///
/// Every opened expression and every told subsumer is one read of `reads_left`, which
/// charges a unit of work for each [`WORK_READS`] of them and checks the run's bounds
/// then. The scan answers `None` when the run stops.
#[allow(clippy::too_many_arguments)]
fn ground_reduce<S: Sink>(
    ix: &Index,
    dx: &DlIx,
    store: &Store,
    inv: impl Fn(Role) -> Option<Role> + Copy,
    e: Ex,
    u: u32,
    depth: u8,
    reads_left: &mut u8,
    out: &mut S,
) -> Option<Reduced> {
    use super::dl_root::count::scanning_n;
    if !scanning_n(reads_left, 1, out) {
        return None;
    }
    if e == TOP {
        return Some(Reduced::Held);
    }
    // a unit of this context's store has its literal interned, so the lookup decides
    // the same whatever the other contexts have interned
    let own = out.dl().lits.get(XLit::Atom(e, RTerm::C(u)), inv);
    if own.is_some_and(|l| store.holds_unit(l, false)) {
        return Some(Reduced::Held);
    }
    let kept = Reduced::To(e);
    let h = ix.head(e);
    Some(match h.node {
        Node::Nominal(k) if k == u => Reduced::Held,
        Node::Conj(a, b) if depth < GROUND_REDUCE_DEPTH && told_only(ix, dx, e) => {
            let told = ix.told_of(h);
            if !scanning_n(reads_left, told.len(), out) {
                return None;
            }
            if !told.iter().all(|&t| t == a || t == b) {
                return Some(kept);
            }
            let ra = ground_reduce(ix, dx, store, inv, a, u, depth + 1, reads_left, out)?;
            let rb = ground_reduce(ix, dx, store, inv, b, u, depth + 1, reads_left, out)?;
            match (ra, rb) {
                (Reduced::Held, r) | (r, Reduced::Held) => r,
                _ => kept,
            }
        }
        Node::Exist(..)
            if depth < GROUND_REDUCE_DEPTH
                && !h.pos
                && negative_exist_inert()
                && told_only(ix, dx, e) =>
        {
            let mut open = Reduced::Held;
            for &t in ix.told_of(h) {
                if !scanning_n(reads_left, 1, out) {
                    return None;
                }
                if dx.is_top_pure_univ(t) {
                    continue;
                }
                match ground_reduce(ix, dx, store, inv, t, u, depth + 1, reads_left, out)? {
                    Reduced::Held => {}
                    r if open == Reduced::Held => open = r,
                    _ => return Some(kept),
                }
            }
            open
        }
        _ => kept,
    })
}

/// Adds a clause the rules derived in this context: a unit over x goes to the EL rules, an
/// empty clause makes the context unsatisfiable, and any other clause goes to the store
/// unless it is redundant.
pub(super) fn derive<S: Sink>(ix: &Index, st: &mut State, (mut body, mut head): Side, out: &mut S) {
    if st.bottom {
        return;
    }
    out.worked(1);
    if !simplify_irreflexive(ix, st, &body, &mut head, out) {
        return;
    }
    // Only an exact empty-body unit delivered from the root via `rpred_c` in this run
    // acquires `Stored::fact = true`; an exact unmodified empty-body root clause (unit or
    // multi-head) acquires `Stored::from_root = true` (item 1435).
    let incoming_root_clause =
        dl(st).is_some_and(|x| x.taking_fact) && body.is_empty() && !head.is_empty();
    let incoming_unit_fact = out.dl().shared_facts && incoming_root_clause && head.len() == 1;
    let dx = dix(ix);
    // a test context's denied class leaves the head
    if let Some(x) = dl(st)
        && !x.neg.is_empty()
    {
        head.retain(|&l| !(l.kind() == X && x.neg.binary_search(&l.atom()).is_ok()));
    }
    // atoms that hold in the context leave the body
    body.retain(|l| !(l.kind() == X && (l.atom() == TOP || st.subs.contains(&l.atom()))));
    // a literal that holds makes the clause redundant, and one that cannot leaves it
    let mut holds = false;
    let cut = dx.order;
    head.retain(|&l| match l.kind() {
        X | Y | F if l.atom() == BOTTOM => false,
        X | F if l.atom() == TOP => {
            holds = true;
            true
        }
        X if st.subs.contains(&l.atom()) => {
            holds = true;
            true
        }
        // with the order between number restrictions, an atom disjoint with a unit of
        // the context cannot hold: the Hyper conclusion with the unit and the
        // disjointness, which subsumes the clause
        X if cut
            && ix
                .disjoint_of(ix.head(l.atom()))
                .iter()
                .any(|set| st.disj.get(set).is_some_and(|&m| m != l.atom())) =>
        {
            false
        }
        F | RL if holds_succ(ix, dx, st, l) => {
            holds = true;
            true
        }
        _ => true,
    });
    if holds {
        return;
    }
    // a rooted run's interned atoms of owl:Thing and owl:Nothing, over constants
    if dx.root.is_some() {
        use super::dl_clause::XLit;
        let lits = &out.dl().lits;
        let inv = |r: Role| dx.inv(ix, r);
        let is = |l: Lit, a: Ex| {
            l.kind() == XL && matches!(lits.view(l, inv), XLit::Atom(b, _) if b == a)
        };
        body.retain(|&l| !is(l, TOP));
        if !simplify_rooted_head(ix, st, &mut head, false, out) {
            return;
        }
        // item 1705: a constant is in its own singleton class in every model, and the
        // context's units decide or shorten the ground atoms that follow from them. A
        // unit keeps its literal, which the counting rules read. Only a run that counts
        // reads them, since the checks of a run without counting compare each
        // conclusion with the store as it is derived.
        if dx.counting
            && !incoming_root_clause
            && ground_truths()
            && !can_promote(dx, st)
            && body.len() + head.len() > 1
        {
            let mut own = None;
            let mut holds = false;
            let mut stopped = false;
            // the unit of work that this conclusion charged covers the first reads
            let mut reads_left = WORK_READS as u8;
            if let Some(x) = dl(st) {
                for slot in &mut head {
                    let l = *slot;
                    if l.kind() != XL {
                        continue;
                    }
                    let XLit::Atom(e, RTerm::C(u)) = out.dl().lits.view(l, inv) else {
                        continue;
                    };
                    if matches!(ix.head(e).node, Node::Nominal(k) if k == u) {
                        own = Some(l);
                        break;
                    }
                    let Some(reduced) =
                        ground_reduce(ix, dx, &x.store, inv, e, u, 0, &mut reads_left, out)
                    else {
                        stopped = true;
                        break;
                    };
                    match reduced {
                        Reduced::Held => holds = true,
                        // a clause that holds is left out, so it interns nothing
                        Reduced::To(to) if to != e && !holds => {
                            // the shorter atom is interned through the admitted path,
                            // whether or not another context has made it
                            match admit_lit(XLit::Atom(to, RTerm::C(u)), inv, out) {
                                Some(Made::Lit(shorter)) => *slot = shorter,
                                Some(Made::True | Made::False) => {}
                                None => {
                                    stopped = true;
                                    break;
                                }
                            }
                        }
                        Reduced::To(_) => {}
                    }
                }
            }
            if stopped {
                // the run stops, and the conclusion is not stored
                mark_interrupted(st);
                return;
            }
            if let Some(l) = own {
                // the clause follows from the unit, which Hyper then reads at the constant
                body.clear();
                head.clear();
                head.push(l);
            } else if holds {
                return;
            }
        }
    }
    body.sort_unstable();
    body.dedup();
    head.sort_unstable();
    head.dedup();
    // Γ ∧ A → Δ ∨ A is a consequence of the marker of A
    if head
        .iter()
        .any(|l| matches!(l.kind(), X | RY) && body.binary_search(l).is_ok())
    {
        return;
    }
    // a rooted run's bodies also hold ground literals, and its equalities and inequalities
    // are tautologies with counting on or off
    if dx.root.is_some()
        && (head
            .iter()
            .any(|l| l.kind() == XL && body.binary_search(l).is_ok())
            || out.dl().lits.complementary(&head, |r| dx.inv(ix, r)))
    {
        return;
    }
    if dx.counting && equality_tautology(&head) {
        return;
    }
    // a run without the root that counts the current element holds x ≈ y and x ≉ y in
    // the general form, which Factor can put in one head (item 1450)
    if dx.counting && dx.root.is_none() && head.iter().any(|l| l.kind() == XL) {
        let lits = &out.dl().lits;
        let inv = |r| dx.inv(ix, r);
        if let (Some(e), Some(n)) = (
            lits.get(XLit::Eq(RTerm::X, RTerm::Y), inv),
            lits.get(XLit::Ne(RTerm::X, RTerm::Y), inv),
        ) && head.binary_search(&e).is_ok()
            && head.binary_search(&n).is_ok()
        {
            return;
        }
    }
    // a hypothetical successor's conclusion with an empty body whose literals hold neither
    // x nor y holds in every model, since the context's clauses hold of every element
    // under no assumption, so it goes to the root as a fact, once, and comes back as the
    // root's facts do, to the contexts registered for its constants; the root's own facts
    // stay here, and the empty clause takes its own path below, which makes this context
    // unsatisfiable and sends the empty clause to its predecessors
    if let Some(root) = dx.root
        && body.is_empty()
        && !head.is_empty()
        && promotes(dx, st)
        && head
            .iter()
            .all(|&l| l.kind() == XL && no_xy(out.dl().lits.view(l, |r| dx.inv(ix, r))))
    {
        let Some(x) = ds_admit(st, out) else {
            return;
        };
        if !x.promoted.contains(head.as_slice()) {
            let Some(clause_bytes) = head
                .len()
                .checked_mul(std::mem::size_of::<Lit>())
                .and_then(|n| n.checked_add(std::mem::size_of::<Clause>()))
            else {
                out.speculative_overflow();
                x.store.interrupted = true;
                return;
            };
            let entry = std::mem::size_of::<Box<[Lit]>>();
            let map_grow = if x.promoted.len() >= x.promoted.capacity() {
                next_hash_table_bytes(x.promoted.capacity(), entry)
            } else {
                Some(0)
            };
            let payload = head.len().checked_mul(std::mem::size_of::<Lit>());
            let Some(bound) = map_grow.and_then(|m| payload.and_then(|p| m.checked_add(p))) else {
                out.speculative_overflow();
                x.store.interrupted = true;
                return;
            };
            let mut prom_guard = DlGuard::new(out);
            if bound > 0 && !prom_guard.admit_add(bound) {
                x.store.interrupted = true;
                return;
            }
            let mut head_opt = Some(head);
            let Some(cid) =
                super::dl_clause::push_clause_admitted(&mut prom_guard, clause_bytes, || {
                    Clause::from_sorted(Vec::new(), head_opt.as_ref().unwrap().clone())
                })
            else {
                x.store.interrupted = true;
                return;
            };
            let head = head_opt.take().unwrap();
            let before = x.promoted.capacity();
            if x.promoted.insert(head.into_boxed_slice()) {
                let delta = hash_table_bytes(x.promoted.capacity(), entry)
                    .saturating_sub(hash_table_bytes(before, entry))
                    + payload.unwrap();
                prom_guard.commit(delta);
                out.send(root, Concl::RFact(cid));
            } else {
                prom_guard.commit(0);
            }
        }
        return;
    }
    // f(x) and g(x) differ under the body when they are in disjoint classes under it, which
    // the clause Γ → f(x) ≉ g(x) states: an f(x) ≈ g(x) leaves the head (negative
    // simplify-reflect), and an f(x) ≉ g(x) makes the clause one that this clause subsumes
    if dx.counting && head.iter().any(|l| matches!(l.kind(), EQ | NE)) {
        let mut a = Vec::new();
        let mut b = Vec::new();
        let mut differ = None;
        // each removal is checked against the head as it stands, without the literal
        let mut k = 0;
        while k < head.len() {
            let l = head[k];
            let Term::Fun(g) = l.term() else {
                k += 1;
                continue;
            };
            if !matches!(l.kind(), EQ | NE) {
                k += 1;
                continue;
            }
            let rest: Vec<Lit> = head.iter().copied().filter(|&m| m != l).collect();
            let read = known(dx, st, &body, &rest, l.fun(), &mut a)
                + known(dx, st, &body, &rest, g, &mut b);
            out.worked(read / WORK_READS);
            let Some((i, j)) = disjoint(ix, &a, &b) else {
                k += 1;
                continue;
            };
            if l.kind() == NE {
                // Γ → Δ₀ ∨ f(x) ≉ g(x), Δ₀ the certificates' other head literals
                let mut h = vec![l];
                if let Some(d) = dl(st) {
                    for c in [i, j] {
                        if let Some(s) = d.store.clauses.get(c as usize) {
                            h.extend(
                                s.c.head()
                                    .iter()
                                    .copied()
                                    .filter(|m| rest.binary_search(m).is_ok()),
                            );
                        }
                    }
                }
                differ = Some(h);
                break;
            }
            head.remove(k);
        }
        if let Some(h) = differ {
            if let Some(x) = ds_admit(st, out) {
                let _ = x.store.add_parts_admitted(body, h, out);
            }
            return;
        }
    }
    if body.is_empty() {
        match head.as_slice() {
            [] => {
                out.me(Concl::Sub(BOTTOM));
                return;
            }
            [l] if l.kind() == X => {
                out.me(Concl::Sub(l.atom()));
                return;
            }
            _ => {}
        }
    }
    if let Some(x) = ds_admit(st, out) {
        let unit_fact = incoming_unit_fact && body.is_empty() && head.len() == 1;
        // Exact unmodified root clause delivered by `rpred_c` (unit or multi-head);
        // `Stored::from_root` is needed only in promoting contexts with `rooted_subsumed`
        // enabled (item 1435), while forwarded units also verify `exact_root` (item 1061).
        let need_from_root = out.dl().rooted_subsumed
            && !dx.counting
            && dx.root.is_some()
            && x.empty_core
            && x.neg.is_empty();
        let exact_root = incoming_root_clause
            && body.is_empty()
            && !head.is_empty()
            && (need_from_root || (out.dl().forwards_facts() && unit_fact))
            && x.taking_root_id
                .is_some_and(|id| out.dl().table.get(id).head() == head.as_slice());
        let is_from_root = exact_root && need_from_root;
        // the root's id goes with the unit only when forwarding is on and the stored clause
        // is the root's own unit
        let root_id = x
            .taking_root_id
            .filter(|_| out.dl().forwards_facts() && unit_fact && exact_root);
        let _ = x.store.add_sorted_parts_admitted(
            body,
            head,
            0,
            (unit_fact, is_from_root, root_id),
            out,
        );
    }
}

/// The classes in a disjointness set that hold of the successor term f(x) when `body`
/// holds and no literal of `head` does: its core when it is a unit, and the atom over f(x)
/// of each certificate in the store whose body is in `body` and whose other head literals
/// are in `head`. Each class comes with the clause that gives it, `u32::MAX` for the core.
/// The answer is the number of clauses it read, which the work bound counts.
fn known(
    dx: &DlIx,
    st: &State,
    body: &[Lit],
    head: &[Lit],
    f: Ex,
    out: &mut Vec<(Ex, u32)>,
) -> usize {
    out.clear();
    let mut read = 0;
    if st.subs.contains(&f)
        && let Some(core) = dx.cores.get(&f)
    {
        out.extend(core.iter().map(|&a| (a, u32::MAX)));
    }
    if let Some(d) = dl(st) {
        let certs = d.store.by_cert.get(&f).map_or(&[][..], |v| v.as_slice());
        read = certs.len();
        for &i in certs {
            let s = &d.store.clauses[i as usize];
            if d.store.is_dead(i as usize)
                || !s.c.body().iter().all(|m| body.binary_search(m).is_ok())
            {
                continue;
            }
            let mut cert = None;
            let mut fits = true;
            for &m in s.c.head() {
                if head.binary_search(&m).is_ok() {
                    continue;
                }
                if cert.is_none() && m.kind() == F && m.fun() == f {
                    cert = Some(m);
                } else {
                    fits = false;
                    break;
                }
            }
            if let (true, Some(m)) = (fits, cert) {
                out.push((m.atom(), i));
            }
        }
    }
    read
}

/// A new clause `id` that certifies terms are in classes of disjointness sets: the stored
/// clauses with an equality or inequality of those terms are derived again, which
/// simplifies them whatever order they came in, and the shorter clause subsumes the old.
fn again<S: Sink>(
    ix: &Index,
    st: &State,
    id: u32,
    c: &Clause,
    found: &mut Found,
    guard: &mut Guard<'_, S>,
) -> bool {
    found.rule = "again";
    let Some(d) = dl(st) else { return true };
    let mut keys: Vec<Ex> = c
        .head()
        .iter()
        .filter(|m| m.kind() == F && !ix.disjoint_of(ix.head(m.atom())).is_empty())
        .map(|m| m.fun())
        .collect();
    keys.sort_unstable();
    keys.dedup();
    for k in keys {
        for &j in d.store.equality_ids(k) {
            let s = &d.store.clauses[j as usize];
            if !d.store.is_dead(j as usize) && j != id {
                let Some(bytes) = side_exact_bytes(s.c.body().len(), s.c.head().len()) else {
                    guard.speculative_overflow();
                    return false;
                };
                if !found.push_admitted(bytes, || (s.c.body().to_vec(), s.c.head().to_vec()), guard)
                {
                    return false;
                }
            }
        }
    }
    true
}

/// The clauses read that count as one derived conclusion for the work bound.
pub(super) const WORK_READS: usize = 16;

/// The reads that a [`Meter`] takes between two checks of the run's bounds, a multiple of
/// [`WORK_READS`] so that a meter that charges its reads charges whole conclusions.
pub(super) const METER_CHECK: usize = 1024;
const _: () = assert!(METER_CHECK.is_multiple_of(WORK_READS));

/// What a [`Meter`] charges to the work bound for the reads it counts.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Bill {
    /// nothing, so that the run's counts of derived conclusions stay as they were
    Nothing,
    /// a conclusion for every [`WORK_READS`] reads, through [`Sink::worked`]
    Work,
    /// as `Work`, and the same count in the repair's statistics, as the repair's scans
    /// count
    Repair,
    /// as `Work`, and the same count in the run's ledger of the guarded dispatch
    /// ([`DlRun::guard_work`]), so that the conclusions a run derived are its work less
    /// that ledger. A meter of this kind ends through [`finish_guard_meter`], which
    /// carries the reads short of a conclusion to the next lookup.
    Guard,
}

/// Roadmap item 1280's meter of the reads of Tier D's rooted rules and of item 1231's
/// marker repair. A read is one entry of an index, one literal of a clause, or one step of a
/// comparison of two premises, and the meter checks the run's bounds once every
/// [`METER_CHECK`] reads. A count of many reads at once is split at each check, and the
/// reads past a check count toward the next one, so that the meter never counts more than
/// `METER_CHECK` reads between two checks, however wide one step is. A step counts its
/// reads before it makes them, so a check that stops the meter comes before the work it
/// counts. A step that scans or copies many literals counts them one at a time or in spans
/// that end short of the next check ([`Meter::span`], [`Meter::scan`], [`Meter::extend`]),
/// so that it also makes no more than `METER_CHECK` reads between two checks. The count
/// since the last check lives in the activation's sink when it has one
/// ([`Sink::meter_reads`]), so that the meters of one activation share one cadence and
/// many short scans cannot read without a check. A meter charges its own reads to the work
/// bound only as its [`Bill`] says, and its charge is the same whatever the cadence, a
/// conclusion for every [`WORK_READS`] of its reads. The memory that a metered step builds
/// is admitted through the caller's [`Guard`] before it is built, as the rest of Tier D
/// admits it.
pub(super) struct Meter {
    /// the reads since the last check, used when the sink keeps no count
    own: std::cell::Cell<usize>,
    /// the reads that the meter has not charged yet
    unbilled: std::cell::Cell<usize>,
    bill: Bill,
    /// whether a check of the bounds stopped the meter, which answers false from then on
    stopped: std::cell::Cell<bool>,
}

/// Takes the reads of `n` up to the next check on the count `at`, true when they reach
/// it, which starts the count again with the rest of `n` still to take.
#[inline]
fn meter_upto(at: &std::cell::Cell<usize>, n: &mut usize) -> bool {
    let k = at.get();
    let room = METER_CHECK.saturating_sub(k);
    if *n < room {
        at.set(k + *n);
        *n = 0;
        return false;
    }
    *n -= room;
    at.set(0);
    #[cfg(test)]
    meter_probe::check(k + room);
    true
}

/// The reads of `want` that a step may count on the count `at` and then make before it
/// counts again: those that stay short of the next check, or one when the next read reaches
/// it. A step that reads in such spans meets the checks where a step that counts each read
/// before it makes it meets them, so that no more than [`METER_CHECK`] reads are made
/// between two checks.
#[inline]
fn span_at(at: &std::cell::Cell<usize>, want: usize) -> usize {
    let room = METER_CHECK.saturating_sub(at.get());
    if room > 1 {
        want.min(room - 1)
    } else {
        want.min(1)
    }
}

impl Meter {
    /// A meter that charges its reads as `bill` says.
    pub(super) fn new(bill: Bill) -> Self {
        Meter {
            own: Default::default(),
            unbilled: Default::default(),
            bill,
            stopped: Default::default(),
        }
    }

    /// A meter that checks the bounds and charges nothing.
    pub(super) fn checks() -> Self {
        Self::new(Bill::Nothing)
    }

    /// Whether the meter answers no further reads, which the harness counts.
    #[inline]
    fn refused(&self) -> bool {
        let stopped = self.stopped.get();
        #[cfg(test)]
        if stopped {
            meter_probe::refused();
        }
        stopped
    }

    /// The conclusions that the reads not charged yet make, which it takes.
    fn take_bill(&self) -> usize {
        let u = self.unbilled.get();
        self.unbilled.set(u % WORK_READS);
        u / WORK_READS
    }

    /// Counts `n` reads that the meter does not charge, which checks the bounds at each
    /// [`METER_CHECK`] reads of the cadence that they reach, false once a check of the
    /// bounds stopped it. A meter that charges takes the reads it charges through
    /// [`Meter::read_mut`].
    #[inline]
    pub(super) fn read<S: Sink + ?Sized>(&self, n: usize, out: &S) -> bool {
        if self.refused() {
            return false;
        }
        #[cfg(test)]
        meter_probe::read(n);
        let mut n = n;
        while meter_upto(out.meter_reads().unwrap_or(&self.own), &mut n) {
            if !self.verdict(out.go_on()) {
                return false;
            }
        }
        true
    }

    /// Counts `n` reads and charges them as the meter's [`Bill`] says at each check, false
    /// once a check of the bounds stopped it.
    #[inline]
    pub(super) fn read_mut<S: Sink>(&self, n: usize, out: &mut S) -> bool {
        if self.refused() {
            return false;
        }
        #[cfg(test)]
        meter_probe::read(n);
        let mut n = n;
        loop {
            let before = n;
            let hit = meter_upto(out.meter_reads().unwrap_or(&self.own), &mut n);
            self.unbill(before - n);
            if !hit {
                return true;
            }
            self.charge(out);
            if !self.verdict(out.go_on()) {
                return false;
            }
        }
    }

    /// Counts `n` reads of a check that a `poll` makes, which takes the conclusions to
    /// charge and answers whether the run goes on, as the diagnostic polls.
    pub(super) fn read_poll(&self, n: usize, poll: &mut dyn FnMut(usize) -> bool) -> bool {
        if self.refused() {
            return false;
        }
        #[cfg(test)]
        meter_probe::read(n);
        let mut n = n;
        loop {
            let before = n;
            let hit = meter_upto(&self.own, &mut n);
            self.unbill(before - n);
            if !hit {
                return true;
            }
            let w = self.take_bill();
            if !self.verdict(poll(w)) {
                return false;
            }
        }
    }

    /// Adds `n` reads made up to a check, or to the end of a count, to the reads not
    /// charged yet, so that a check that stops the meter charges none of the reads after it.
    #[inline]
    fn unbill(&self, n: usize) {
        if self.bill != Bill::Nothing {
            self.unbilled.set(self.unbilled.get().saturating_add(n));
        }
    }

    /// Counts the next span of a step of `want` reads ([`span_at`]) and gives its length,
    /// `None` once a check of the bounds stopped the meter. The step makes the span's reads
    /// before it asks for the next span.
    #[inline]
    pub(super) fn span<S: Sink + ?Sized>(&self, want: usize, out: &S) -> Option<usize> {
        let n = span_at(out.meter_reads().unwrap_or(&self.own), want);
        self.read(n, out).then_some(n)
    }

    /// Visits the elements of `src` in spans, a read each, until `f` answers false:
    /// `Some(true)` when it visited them all, `Some(false)` when `f` ended the visit, and
    /// `None` once a check of the bounds stopped the meter.
    #[inline]
    pub(super) fn scan<T, S: Sink + ?Sized>(
        &self,
        src: &[T],
        out: &S,
        mut f: impl FnMut(&T) -> bool,
    ) -> Option<bool> {
        let mut rest = src;
        while !rest.is_empty() {
            let n = self.span(rest.len(), out)?;
            let (now, later) = rest.split_at(n);
            for x in now {
                #[cfg(test)]
                meter_probe::visit(1);
                if !f(x) {
                    return Some(false);
                }
            }
            rest = later;
        }
        Some(true)
    }

    /// Copies `src` onto the end of `dst` in spans, a read for each element, false once a
    /// check of the bounds stopped the meter. The caller gave `dst` its capacity.
    #[inline]
    pub(super) fn extend<T: Copy, S: Sink + ?Sized>(
        &self,
        dst: &mut Vec<T>,
        src: &[T],
        out: &S,
    ) -> bool {
        let mut rest = src;
        while !rest.is_empty() {
            let Some(n) = self.span(rest.len(), out) else {
                return false;
            };
            let (now, later) = rest.split_at(n);
            #[cfg(test)]
            let had = dst.len();
            dst.extend_from_slice(now);
            #[cfg(test)]
            meter_probe::visit(dst.len() - had);
            rest = later;
        }
        true
    }

    fn verdict(&self, go: bool) -> bool {
        if !go {
            self.stopped.set(true);
        }
        go
    }

    /// Charges the reads that make whole conclusions and keeps the rest.
    fn charge<S: Sink>(&self, out: &mut S) {
        let w = self.take_bill();
        match self.bill {
            Bill::Nothing => {}
            Bill::Work => out.worked(w),
            Bill::Repair => {
                out.dl().count_mrepair(w);
                out.worked(w);
            }
            Bill::Guard => {
                out.dl().count_guard(w);
                out.worked(w);
            }
        }
    }

    /// Ends the meter: charges the reads since its last charge, dropping fewer than
    /// [`WORK_READS`], as the repair's scans have always ended.
    pub(super) fn end<S: Sink>(self, out: &mut S) {
        self.charge(out);
        self.unbilled.set(0);
    }

    /// Ends a meter of a `poll`: charges the reads since its last check and checks the
    /// bounds, false when the check stopped it.
    pub(super) fn end_poll(self, poll: &mut dyn FnMut(usize) -> bool) -> bool {
        let w = self.take_bill();
        !self.stopped.get() && poll(w)
    }

    /// Whether a check of the bounds stopped the meter.
    pub(super) fn stopped(&self) -> bool {
        self.stopped.get()
    }
}

/// What the meters of the current thread counted, for item 1280's harness: the reads, the
/// checks, the most reads between two checks, and the reads asked of a meter that a check
/// had stopped.
#[cfg(test)]
pub(super) mod meter_probe {
    use std::cell::Cell;
    std::thread_local! {
        static READS: Cell<usize> = const { Cell::new(0) };
        static CHECKS: Cell<usize> = const { Cell::new(0) };
        static MOST: Cell<usize> = const { Cell::new(0) };
        static REFUSED: Cell<usize> = const { Cell::new(0) };
        static SINCE: Cell<usize> = const { Cell::new(0) };
        static GAP: Cell<usize> = const { Cell::new(0) };
        static QUIET: Cell<bool> = const { Cell::new(false) };
    }
    /// Leaves the reads that a step makes without a meter out of [`visit`]'s count until the
    /// answer drops.
    pub(in crate::classify) fn quiet() -> impl Drop {
        struct Quiet(bool);
        impl Drop for Quiet {
            fn drop(&mut self) {
                QUIET.with(|c| c.set(self.0));
            }
        }
        Quiet(QUIET.with(|c| c.replace(true)))
    }
    pub(in crate::classify) fn read(n: usize) {
        READS.with(|c| c.set(c.get() + n));
    }
    pub(in crate::classify) fn check(k: usize) {
        CHECKS.with(|c| c.set(c.get() + 1));
        MOST.with(|c| c.set(c.get().max(k)));
        SINCE.with(|c| c.set(0));
    }
    /// Counts `n` reads that a metered step made at the point where it made them, the
    /// literals it visited or the elements it copied.
    pub(in crate::classify) fn visit(n: usize) {
        if QUIET.with(|c| c.get()) {
            return;
        }
        let k = SINCE.with(|c| {
            let k = c.get() + n;
            c.set(k);
            k
        });
        GAP.with(|c| c.set(c.get().max(k)));
    }
    /// Clears and gives back the most reads that metered steps made between two checks,
    /// as [`visit`] counted them at the point of use.
    pub(in crate::classify) fn take_gap() -> usize {
        SINCE.with(|c| c.set(0));
        GAP.with(|c| c.replace(0))
    }
    pub(in crate::classify) fn refused() {
        REFUSED.with(|c| c.set(c.get() + 1));
    }
    /// Clears the counts and gives back what they held: reads, checks and the most reads
    /// between two checks.
    pub(in crate::classify) fn take() -> (usize, usize, usize) {
        REFUSED.with(|c| c.set(0));
        (
            READS.with(|c| c.replace(0)),
            CHECKS.with(|c| c.replace(0)),
            MOST.with(|c| c.replace(0)),
        )
    }
    /// Clears and gives back the reads asked of stopped meters since the last take.
    pub(in crate::classify) fn take_refused() -> usize {
        REFUSED.with(|c| c.replace(0))
    }
}

/// A class of `a` and one of `b` in a disjointness set, with the clauses that give them.
fn disjoint(ix: &Index, a: &[(Ex, u32)], b: &[(Ex, u32)]) -> Option<(u32, u32)> {
    a.iter().find_map(|&(x, i)| {
        let sx = ix.disjoint_of(ix.head(x));
        if sx.is_empty() {
            return None;
        }
        b.iter().find_map(|&(y, j)| {
            (y != x && ix.disjoint_of(ix.head(y)).iter().any(|s| sx.contains(s))).then_some((i, j))
        })
    })
}

/// Visit the indexed clauses in order. Only the final posting of a datatype
/// premise can request checker rows, after all its ordinary clauses.
#[allow(clippy::too_many_arguments)]
pub(super) fn with_hyper_rows<S: Sink>(
    ix: &Index,
    st: &mut State,
    ids: &[u32],
    d: Ex,
    u: Option<u32>,
    found: &mut Found,
    out: &mut Guard<'_, S>,
    mut apply: impl FnMut(&mut State, &mut Guard<'_, S>, &mut Found, &[Ex], &[Ex]) -> bool,
) -> bool {
    let dx = dix(ix);
    for &id in ids {
        let Some((body, head)) = dx.clauses.get(id as usize) else {
            debug_assert_eq!(id as usize, dx.clauses.len());
            return dx
                .theory
                .as_ref()
                .expect("datatype posting")
                .with_rows(ix, d, u, st, out, found, apply);
        };
        if !apply(st, out, found, body, head) {
            return false;
        }
    }
    true
}

#[allow(clippy::too_many_arguments)]
fn hyper_x<S: Sink>(
    ix: &Index,
    st: &mut State,
    ids: &[u32],
    d: Ex,
    prem: &Side,
    found: &mut Found,
    out: &mut Guard<'_, S>,
) -> bool {
    let dx = dix(ix);
    let probes = dx.guard_probes(super::dl_absorb::LOCAL);
    if probes > 0 {
        // the search of the directory's atoms is charged to the work bound before the
        // lookup makes it, whether or not the atom has a directory
        let meter = Meter::new(Bill::Guard);
        if !meter.read_mut(probes, out) {
            finish_guard_meter(meter, out);
            return false;
        }
        let Some(view) = dx.guard_view(super::dl_absorb::LOCAL, d) else {
            return finish_guard_meter(meter, out)
                && with_hyper_rows(
                    ix,
                    st,
                    ids,
                    d,
                    None,
                    found,
                    out,
                    |st, out, found, body, head| {
                        hyper_clause(ix, st, body, head, d, prem, found, out)
                    },
                );
        };
        found.rule = "hyper";
        // the reads of the lookup and of the merge are charged to the work bound
        let mut present = [0u32; super::dl_absorb::PRESENT];
        let narrowed = match present_partners_x(dx, st, &view, &mut present, out, &meter) {
            // a check of the bounds stopped the lookup, as it stops a row's handler
            None => {
                finish_guard_meter(meter, out);
                return false;
            }
            Some(n) if n <= present.len() && n < view.len() => Some(n),
            // the context holds every partner, or more than one dispatch merges, and
            // visits the whole posting
            Some(_) => None,
        };
        if let Some(n) = narrowed {
            let mut merge = view.merging(&present[..n]);
            let mut done = true;
            loop {
                // the heads that the step compares count before it reads them
                if !meter.read_mut(merge.reads(), out) {
                    done = false;
                    break;
                }
                let Some(id) = merge.step() else {
                    break;
                };
                if !with_hyper_rows(
                    ix,
                    st,
                    std::slice::from_ref(&id),
                    d,
                    None,
                    found,
                    out,
                    |st, out, found, body, head| {
                        hyper_clause(ix, st, body, head, d, prem, found, out)
                    },
                ) {
                    done = false;
                    break;
                }
            }
            #[cfg(debug_assertions)]
            if done {
                same_present_x(dx, st, &view, &present[..n], out);
            }
            return finish_guard_meter(meter, out) && done;
        }
        if !finish_guard_meter(meter, out) {
            return false;
        }
    }
    with_hyper_rows(
        ix,
        st,
        ids,
        d,
        None,
        found,
        out,
        |st, out, found, body, head| hyper_clause(ix, st, body, head, d, prem, found, out),
    )
}

/// Whether the context holds a premise of `a(x)` that [`hyper_clause`] would take as the
/// partner of a body atom: a unit, or a live stored clause whose maximal literal is the
/// atom, under the same policy for selected clauses as [`for_each_partner_x`]. Each stored
/// entry it passes is a read of `meter`. `None` once a check of the bounds stopped it.
#[inline]
fn holds_partner_x<S: Sink>(st: &State, out: &mut S, meter: &Meter, a: Ex) -> Option<bool> {
    if st.subs.contains(&a) {
        return Some(true);
    }
    let Some(entries) = dl(st).and_then(|d| d.store.by_x.get(&a).map(|v| (d, v))) else {
        return Some(false);
    };
    let (d, entries) = entries;
    let allow_sel = sel_partners_x();
    for &i in entries {
        if !meter.read_mut(1, out) {
            return None;
        }
        let s = &d.store.clauses[i as usize];
        if !d.store.is_dead(i as usize) && (allow_sel || !s.sel) {
            return Some(true);
        }
    }
    Some(false)
}

/// The groups of `view` whose partner the context holds a premise of, written to
/// `present` in no particular order, and their number. The answer is one more than the
/// room of `present` as soon as the context holds more, and `None` once a check of the
/// bounds stopped the lookup.
///
/// A view with many more groups than the context has atoms is read from the context's
/// side, with one search of the view for each atom the context holds. Any other view is
/// read from its own side, with one probe of the context for each group. Both read the
/// same test, [`holds_partner_x`], and a debug build checks that they find the same groups.
/// The reads of the side taken go to `meter`, which charges them as its [`Bill`] says. The
/// debug build's second lookup charges nothing.
#[cfg_attr(not(test), allow(unused_variables))]
fn present_partners_x<S: Sink>(
    dx: &DlIx,
    st: &State,
    view: &super::dl_absorb::View<'_>,
    present: &mut [u32; super::dl_absorb::PRESENT],
    out: &mut S,
    meter: &Meter,
) -> Option<usize> {
    #[cfg(test)]
    if dx.absorb & super::dl_absorb::ONE_WAY != 0 {
        // the unsound variant that the tests must tell apart: the common atom never
        // looks for its partners, so a row fires only when its rare atom arrives last
        return Some(0);
    }
    let held = st.subs.len() + dl(st).map_or(0, |d| d.store.by_x.len());
    let from_context = view.len() / 2 > held;
    #[cfg(test)]
    let from_context = {
        use super::dl_absorb::{FROM_CONTEXT, FROM_VIEW};
        match dx.absorb & (FROM_VIEW | FROM_CONTEXT) {
            FROM_VIEW => false,
            FROM_CONTEXT => true,
            _ => from_context,
        }
    };
    if !from_context {
        return present_from_view_x(st, view, present, out, meter);
    }
    let n = present_from_context_x(st, view, present, out, meter)?;
    #[cfg(debug_assertions)]
    {
        let check = Meter::checks();
        let mut other = [0u32; super::dl_absorb::PRESENT];
        if let Some(m) = present_from_view_x(st, view, &mut other, out, &check) {
            let room = present.len();
            debug_assert!(
                (n > room && m > room)
                    || super::dl_absorb::same_groups(
                        &present[..n.min(room)],
                        &other[..m.min(room)]
                    ),
                "the two sides of the lookup over x differ: {:?} against {:?}",
                &present[..n.min(room)],
                &other[..m.min(room)]
            );
        }
    }
    Some(n)
}

/// A debug build's check that a dispatch left the context's premises of the partners as
/// the lookup found them. The rows are chosen before the first of them runs, so a premise
/// that a row's handler added to the context would be one the plain posting reads and
/// the dispatch does not. The check charges nothing and compares on the stack.
#[cfg(debug_assertions)]
#[cfg_attr(not(test), allow(unused_variables))]
fn same_present_x<S: Sink>(
    dx: &DlIx,
    st: &State,
    view: &super::dl_absorb::View<'_>,
    before: &[u32],
    out: &mut S,
) {
    #[cfg(test)]
    if dx.absorb & super::dl_absorb::ONE_WAY != 0 {
        return;
    }
    let mut after = [0u32; super::dl_absorb::PRESENT];
    let Some(m) = present_from_view_x(st, view, &mut after, out, &Meter::checks()) else {
        return;
    };
    debug_assert!(
        m <= after.len() && super::dl_absorb::same_groups(before, &after[..m.min(after.len())]),
        "a dispatch changed the partners that the context holds: {before:?} became {:?}",
        &after[..m.min(after.len())]
    );
}

/// Adds group `g` to the first `n` of `present`, false once they pass its room.
#[inline]
fn put_present(present: &mut [u32; super::dl_absorb::PRESENT], n: &mut usize, g: usize) -> bool {
    if *n < present.len() {
        present[*n] = g as u32;
    }
    *n += 1;
    *n <= present.len()
}

/// [`present_partners_x`] from the directory's side.
fn present_from_view_x<S: Sink>(
    st: &State,
    view: &super::dl_absorb::View<'_>,
    present: &mut [u32; super::dl_absorb::PRESENT],
    out: &mut S,
    meter: &Meter,
) -> Option<usize> {
    let mut n = 0usize;
    for g in 0..view.len() {
        if !meter.read_mut(1, out) {
            return None;
        }
        if holds_partner_x(st, out, meter, view.partner(g))? && !put_present(present, &mut n, g) {
            break;
        }
    }
    Some(n)
}

/// [`present_partners_x`] from the context's side: its units, and the atoms that its
/// store indexes a processed clause under.
fn present_from_context_x<S: Sink>(
    st: &State,
    view: &super::dl_absorb::View<'_>,
    present: &mut [u32; super::dl_absorb::PRESENT],
    out: &mut S,
    meter: &Meter,
) -> Option<usize> {
    let mut n = 0usize;
    // each search of the view counts the entries of the directory that it reads, beside
    // the entry of the context that asks for it
    let probes = view.probes();
    for &a in st.subs.iter() {
        if !meter.read_mut(1 + probes, out) {
            return None;
        }
        if let Some(g) = view.find(a)
            && !put_present(present, &mut n, g)
        {
            return Some(n);
        }
    }
    for &a in dl(st).into_iter().flat_map(|d| d.store.by_x.keys()) {
        if !meter.read_mut(1, out) {
            return None;
        }
        // a unit of the atom gave its group above
        if st.subs.contains(&a) {
            continue;
        }
        if !meter.read_mut(probes, out) {
            return None;
        }
        let Some(g) = view.find(a) else {
            continue;
        };
        if holds_partner_x(st, out, meter, a)? && !put_present(present, &mut n, g) {
            return Some(n);
        }
    }
    Some(n)
}

/// Hyper with a clause of case analysis, with `prem` as the premise of its body atom
/// `d`: the other atoms' premises, and the head as literals over x. Pre-admits `Found::prods`
/// growth, `lists`/`base` payloads, and `prune` scratch before constructing any partner list.
#[allow(clippy::too_many_arguments)]
fn hyper_clause<S: Sink>(
    ix: &Index,
    st: &State,
    body: &[Ex],
    head: &[Ex],
    d: Ex,
    prem: &Side,
    found: &mut Found,
    guard: &mut Guard<'_, S>,
) -> bool {
    found.rule = "hyper";
    let dx = dix(ix);
    if dx.root.is_some() {
        let meter = Meter::checks();
        let mut stopped = false;
        let Some(keep) = meter.scan(head, &*guard, |&h| {
            if head_x_holds(st, h) {
                return false;
            }
            match head_x_kept_metered(ix, dx, st, h, &meter, &*guard) {
                Some(true) => prem.0.binary_search(&Lit::x(h)).is_err(),
                Some(false) => true,
                None => {
                    stopped = true;
                    false
                }
            }
        }) else {
            return false;
        };
        if stopped {
            return false;
        }
        if !keep {
            return true;
        }
    }
    let empty_side = unit();
    let Some(mut lists_bytes) = body.len().checked_mul(std::mem::size_of::<Vec<Side>>()) else {
        guard.speculative_overflow();
        return false;
    };
    let mut max_list_len = 0usize;
    let mut overflow = false;
    for &a in body.iter() {
        let mut count = 0usize;
        let mut sides_bytes = 0usize;
        if a == d {
            count = 1;
            let Some(b) = side_exact_bytes(prem.0.len(), prem.1.len()) else {
                overflow = true;
                break;
            };
            sides_bytes = b;
        } else {
            for_each_partner_x(st, a, |pb, ph, without| {
                let Some(sb) = side_parts_bytes(&empty_side, pb, ph, without, None)
                    .and_then(|b| sides_bytes.checked_add(b))
                else {
                    overflow = true;
                    return false;
                };
                let Some(nc) = count.checked_add(1) else {
                    overflow = true;
                    return false;
                };
                count = nc;
                sides_bytes = sb;
                true
            });
            if overflow {
                break;
            }
        }
        if count == 0 {
            return true;
        }
        max_list_len = max_list_len.max(count);
        let Some(pos_bytes) = count
            .checked_mul(std::mem::size_of::<Side>())
            .and_then(|b| b.checked_add(sides_bytes))
            .and_then(|b| lists_bytes.checked_add(b))
        else {
            overflow = true;
            break;
        };
        lists_bytes = pos_bytes;
    }
    if overflow {
        guard.speculative_overflow();
        return false;
    }
    let Some(base_bytes) = side_exact_bytes(0, head.len()) else {
        guard.speculative_overflow();
        return false;
    };
    let Some(prod_bytes) = lists_bytes.checked_add(base_bytes) else {
        guard.speculative_overflow();
        return false;
    };
    let prune_scratch = if max_list_len < 2 {
        0
    } else {
        let Some(ps) = max_list_len.checked_mul(PRUNE_SCRATCH_ELEM) else {
            guard.speculative_overflow();
            return false;
        };
        ps
    };
    found.push_product_admitted(
        prod_bytes,
        prune_scratch,
        0,
        false,
        || {
            let mut lists = Vec::with_capacity(body.len());
            for &a in body.iter() {
                if a == d {
                    lists.push(vec![(prem.0.clone(), prem.1.clone())]);
                } else {
                    let mut count = 0usize;
                    for_each_partner_x(st, a, |_, _, _| {
                        count += 1;
                        true
                    });
                    let mut v = Vec::with_capacity(count);
                    for_each_partner_x(st, a, |pb, ph, without| {
                        v.push(merge_parts(&empty_side, pb, ph, without, None));
                        true
                    });
                    lists.push(v);
                }
            }
            let mut h_lits = Vec::with_capacity(head.len());
            for &h in head.iter() {
                h_lits.push(Lit::x(h));
            }
            (lists, (Vec::new(), h_lits))
        },
        guard,
    )
}

/// The universals of the holders over the successor term f, which x reaches by r: the
/// units' through the propagations, and the stored holders', each with `prem`, the premise
/// of `r(x, f(x))`.
fn univ_over<S: Sink>(
    ix: &Index,
    st: &State,
    f: Ex,
    r: Role,
    prem: &Side,
    found: &mut Found,
    guard: &mut Guard<'_, S>,
) -> bool {
    found.rule = "univ";
    let roles = &ix.roles;
    let dx = dix(ix);
    if r >= dx.base {
        return true;
    }
    let meter = Meter::checks();
    for &(s, x) in &st.props {
        if dx.root.is_some() && !meter.read(1, &*guard) {
            return false;
        }
        if let Some(t) = roles.inv(s)
            && (dx.counting || dx.reaches(t))
            && dx.carries(t)
            && roles.sub(r, t)
        {
            let add = Lit::f(f, x);
            if dx.root.is_some() && (x == TOP || holds_succ(ix, dx, st, add)) {
                continue;
            }
            let Some(bytes) = side_parts_bytes(prem, &[], &[], None, Some(add)) else {
                guard.speculative_overflow();
                return false;
            };
            if !found.push_admitted(bytes, || with_exact(prem, add), guard) {
                return false;
            }
        }
    }
    let Some(d) = dl(st) else { return true };
    let mut holders: Vec<Ex> = d
        .store
        .by_x
        .keys()
        .copied()
        .filter(|&b| dx.may_have_universal(b))
        .collect();
    holders.sort_unstable();
    let mut ps = Vec::new();
    for b in holders {
        if dx.root.is_some() && !meter.read(1, &*guard) {
            return false;
        }
        if st.subs.contains(&b) {
            continue;
        }
        alls(ix, b, &mut ps);
        for &(t, c) in &ps {
            if dx.root.is_some() && !meter.read(1, &*guard) {
                return false;
            }
            if roles.sub(r, t) {
                let add = Lit::f(f, c);
                if dx.root.is_some() && (c == TOP || holds_succ(ix, dx, st, add)) {
                    continue;
                }
                // the inference is local to the context, so a selected holder takes part
                for i in d.store.with_x(b) {
                    let cl = &d.store.clauses[i as usize].c;
                    let w = Some(Lit::x(b));
                    let Some(bytes) = side_parts_bytes(prem, cl.body(), cl.head(), w, Some(add))
                    else {
                        guard.speculative_overflow();
                        return false;
                    };
                    if !found.push_admitted(
                        bytes,
                        || merge_parts(prem, cl.body(), cl.head(), w, Some(add)),
                        guard,
                    ) {
                        return false;
                    }
                }
            }
        }
    }
    true
}

/// Borrowed holder premise source for [`at_most`], avoiding eager `Vec<Side>` allocation
/// before admission.
#[derive(Clone, Copy)]
pub(super) enum Holder<'a> {
    Class(Ex),
    Unit,
    Prem(&'a Side),
}

fn for_each_holder(
    st: &State,
    holder: Holder<'_>,
    mut cb: impl FnMut(&[Lit], &[Lit], Option<Lit>) -> bool,
) -> bool {
    match holder {
        Holder::Class(m) => for_each_partner_x(st, m, cb),
        Holder::Unit => cb(&[], &[], None),
        Holder::Prem(p) => cb(&p.0, &p.1, None),
    }
}

#[derive(Clone, Copy)]
pub(super) enum AtMostFixed<'a> {
    /// The neighbour and the rest of its premise, with the premise's own literal when
    /// it is a rooted edge from x to a ground term.
    Edge(RTerm, &'a Side, Option<Lit>),
    Predecessor,
}

#[cfg(test)]
thread_local! {
    static AT_MOST_COVER_TEST: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

/// Runs `f` with [`at_most_cover`] forced on or off on the current thread, for the
/// comparisons of the tests.
#[cfg(test)]
pub(crate) fn with_at_most_cover<R>(on: bool, f: impl FnOnce() -> R) -> R {
    struct Reset(Option<bool>);
    impl Drop for Reset {
        fn drop(&mut self) {
            AT_MOST_COVER_TEST.with(|c| c.set(self.0));
        }
    }
    let prev = AT_MOST_COVER_TEST.with(|c| c.replace(Some(on)));
    let _reset = Reset(prev);
    f()
}

/// Whether the at-most rule of a rooted run leaves out a stored edge whose conclusions
/// with a new edge all hold one of the two premises (F24, item 1705).
#[inline]
pub(super) fn at_most_cover() -> bool {
    #[cfg(test)]
    if let Some(v) = AT_MOST_COVER_TEST.with(|c| c.get()) {
        return v;
    }
    true
}

fn has_predecessor(st: &State) -> bool {
    !st.back.is_empty() || dl(st).is_some_and(|d| !d.dpreds.is_empty())
}

/// The at-most restriction `≤n q` of a holder: each choice of n+1 different neighbour
/// terms that x reaches by a role below q, including rooted edges to ground terms,
/// with a premise for each and for the holder, gives the equalities of every pair (DL4).
/// The predecessor is a neighbour through the body atom `q(x, y)`. A fixed candidate is
/// the neighbour whose premise arrived last, and `holder` is the holder's borrowed premise
/// source. Compact candidate metadata buffers (`refs`, `cands`) are pre-admitted
/// before allocation and remain covered for their full lifetime across product reservations
/// and prune.
#[allow(clippy::too_many_arguments)]
pub(super) fn at_most<S: Sink>(
    ix: &Index,
    st: &State,
    n: u32,
    q: Role,
    holder: Holder<'_>,
    fixed: Option<AtMostFixed<'_>>,
    extra: &[Ex],
    found: &mut Found,
    guard: &mut Guard<'_, S>,
) -> bool {
    use std::mem::size_of;
    enum CandKind {
        Y(Role),
        /// x as its own neighbour, by the premises of the unary atom (item 1450)
        SelfX(Ex),
        Unit,
        Fixed,
        Refs(usize, usize),
    }
    struct AtMostCand {
        term: RTerm,
        kind: CandKind,
        count: usize,
        bytes: usize,
    }

    found.rule = if extra.is_empty() { "atmost" } else { "lazy" };
    // A lazy clause `body -> extra ⊔ ⋁ (z_i ≈ z_j)` is already satisfied whenever any head
    // atom in `extra` holds unconditionally in this context (e.g., proved algebraically).
    if !extra.is_empty() && extra.iter().any(|&h| h == TOP || st.subs.contains(&h)) {
        return true;
    }
    let dx = dix(ix);
    let empty_side = unit();

    // 1. Count holder premises directly from borrowed storage with zero heap allocations.
    let mut holder_count = 0usize;
    let mut holder_sides_bytes = 0usize;
    let mut overflow = false;
    for_each_holder(st, holder, |pb, ph, without| {
        let Some(sb) = side_parts_bytes(&empty_side, pb, ph, without, None)
            .and_then(|b| holder_sides_bytes.checked_add(b))
        else {
            overflow = true;
            return false;
        };
        let Some(nc) = holder_count.checked_add(1) else {
            overflow = true;
            return false;
        };
        holder_count = nc;
        holder_sides_bytes = sb;
        true
    });
    if overflow {
        guard.speculative_overflow();
        return false;
    }
    if holder_count == 0 {
        return true;
    }
    let Some(holder_bytes) = holder_count
        .checked_mul(size_of::<Side>())
        .and_then(|b| b.checked_add(holder_sides_bytes))
    else {
        guard.speculative_overflow();
        return false;
    };

    let predecessor_only = matches!(fixed, Some(AtMostFixed::Predecessor));
    // A context that sends its ground conclusions to the root stores none of them, so
    // only the other contexts leave out an edge whose conclusions a premise subsumes.
    let beside = match fixed {
        Some(AtMostFixed::Edge(_, p, Some(l))) if at_most_cover() && !can_promote(dx, st) => {
            Some((l, p))
        }
        _ => None,
    };
    let fixed = match fixed {
        Some(AtMostFixed::Edge(t, p, _)) => Some((t, p)),
        _ => None,
    };
    let fixed_bytes = if let Some((_, p)) = fixed {
        let Some(b) =
            side_exact_bytes(p.0.len(), p.1.len()).and_then(|sb| sb.checked_add(size_of::<Side>()))
        else {
            guard.speculative_overflow();
            return false;
        };
        b
    } else {
        0
    };

    // 2. Count unit successor terms and non-unit stored role clause references (0 allocs).
    let mixed = dx.root.is_some();
    // Pred checks this body atom against the predecessor's actual role premises.
    let has_y = dx
        .inv(ix, q)
        .filter(|&i| dx.carries(i) || mixed && has_predecessor(st));
    debug_assert!(!predecessor_only || has_y.is_some());
    let rf_possible = !((q < dx.base && !dx.reaches(q) && !dx.counting) || !dx.carries(q));
    let is_unit_rf = |e: Ex| -> bool {
        q < dx.base
            && st.subs.contains(&e)
            && role_of(ix, e).is_some_and(|r| ix.roles.sub(r, q))
            && into_nominal(ix, e).is_none()
    };

    let mut units_count = 0usize;
    let mut fixed_in_units = false;
    if rf_possible && q < dx.base {
        let below = dx.below.get(q as usize).map_or(&[][..], |v| v.as_slice());
        if below.len() <= st.subs.len() {
            for &e in below {
                if st.subs.contains(&e) && into_nominal(ix, e).is_none() {
                    units_count += 1;
                    if fixed.is_some_and(|(g, _)| g == RTerm::Fx(e)) {
                        fixed_in_units = true;
                    }
                }
            }
        } else {
            for &e in &st.subs {
                if role_of(ix, e).is_some_and(|r| ix.roles.sub(r, q))
                    && into_nominal(ix, e).is_none()
                {
                    units_count += 1;
                    if fixed.is_some_and(|(g, _)| g == RTerm::Fx(e)) {
                        fixed_in_units = true;
                    }
                }
            }
        }
    }

    let mut refs_len = 0usize;
    // The carried-role estimate describes ordinary existential witnesses. A
    // rooted store can also hold an actual role premise from a rewrite.
    if (rf_possible || mixed)
        && let Some(d) = dl(st)
    {
        for (&s, v) in &d.store.by_rl {
            if dx.sub(ix, s, q) {
                for &i in v {
                    if d.store.is_dead(i as usize) {
                        continue;
                    }
                    let Some(l) = d.store.max_of(i, |l| l.kind() == RL) else {
                        continue;
                    };
                    let f = l.fun();
                    if is_unit_rf(f) {
                        continue;
                    }
                    if fixed.is_some_and(|(g, _)| g == RTerm::Fx(f)) {
                        continue;
                    }
                    let Some(nr) = refs_len.checked_add(1) else {
                        guard.speculative_overflow();
                        return false;
                    };
                    refs_len = nr;
                }
            }
        }
    }

    let rf_refs_len = refs_len;
    let mut mixed_overflow = false;
    if mixed
        && !super::dl_root::count::local_edges(ix, st, q, beside, found, guard, |t, _, _| {
            if fixed.is_some_and(|(g, _)| g == t) {
                return true;
            }
            let Some(n) = refs_len.checked_add(1) else {
                mixed_overflow = true;
                return false;
            };
            refs_len = n;
            true
        })
    {
        if mixed_overflow {
            guard.speculative_overflow();
        }
        return false;
    }

    // 3. Admit and build exact-capacity edge references, without materializing sides.
    let Some(refs_bytes) = refs_len.checked_mul(size_of::<(RTerm, u32, Lit)>()) else {
        guard.speculative_overflow();
        return false;
    };
    let Some(need_refs) = found.held_bytes().checked_add(refs_bytes) else {
        guard.speculative_overflow();
        return false;
    };
    if !guard.ensure_admitted(need_refs) {
        return false;
    }
    let mut refs: Vec<(RTerm, u32, Lit)> = Vec::with_capacity(refs_len);
    if rf_refs_len > 0
        && let Some(d) = dl(st)
    {
        for (&s, v) in &d.store.by_rl {
            if dx.sub(ix, s, q) {
                for &i in v {
                    if d.store.is_dead(i as usize) {
                        continue;
                    }
                    let Some(l) = d.store.max_of(i, |l| l.kind() == RL) else {
                        continue;
                    };
                    let f = l.fun();
                    if is_unit_rf(f) || fixed.is_some_and(|(g, _)| g == RTerm::Fx(f)) {
                        continue;
                    }
                    refs.push((RTerm::Fx(f), i, l));
                }
            }
        }
    }
    if mixed
        && refs.len() < refs_len
        && !super::dl_root::count::local_edges(ix, st, q, beside, found, guard, |t, i, l| {
            if fixed.is_none_or(|(g, _)| g != t) {
                refs.push((t, i, l));
            }
            true
        })
    {
        drop(refs);
        guard.release_to(found.held_bytes());
        return false;
    }
    debug_assert_eq!(refs.len(), refs_len);
    refs.sort_unstable();
    debug_assert_eq!(refs.capacity(), refs_len);

    // 3b. x is its own neighbour when the atom of the diagonal of q holds of it (item
    //     1450). A fixed x is the new premise of that atom, which `fixed` already holds.
    let mut self_cand: Option<(Ex, usize, usize)> = None;
    if let Some(&a) = dx.self_of.get(&q)
        && fixed.is_none_or(|(g, _)| g != RTerm::X)
    {
        let mut count = 0usize;
        let mut sides = 0usize;
        let mut over = false;
        let meter = Meter::checks();
        let out = &*guard;
        let visited = for_each_partner_x_read(st, out, &meter, a, |pb, ph, without| {
            let Some(b) = super::dl_root::side_parts_bytes_read(
                &meter,
                out,
                &empty_side,
                pb,
                ph,
                without,
                None,
            ) else {
                return false;
            };
            let Some(b) = b.and_then(|b| sides.checked_add(b)) else {
                over = true;
                return false;
            };
            sides = b;
            count += 1;
            true
        });
        let stopped = !visited && !over;
        let bytes = count
            .checked_mul(size_of::<Side>())
            .and_then(|b| b.checked_add(sides));
        match bytes {
            _ if stopped => {
                drop(refs);
                guard.release_to(found.held_bytes());
                return false;
            }
            _ if over => {
                drop(refs);
                guard.release_to(found.held_bytes());
                guard.speculative_overflow();
                return false;
            }
            None => {
                drop(refs);
                guard.release_to(found.held_bytes());
                guard.speculative_overflow();
                return false;
            }
            Some(_) if count == 0 => {}
            Some(b) => self_cand = Some((a, count, b)),
        }
    }

    // 4. Count exact candidate terms and check bounds BEFORE allocating `cands`.
    let mut distinct_ref_terms = 0usize;
    let mut prev_term: Option<RTerm> = None;
    for &(f, _, _) in &refs {
        if prev_term != Some(f) {
            distinct_ref_terms += 1;
            prev_term = Some(f);
        }
    }
    let fixed_extra = usize::from(fixed.is_some() && !fixed_in_units);
    let cand_len = usize::from(has_y.is_some())
        + usize::from(self_cand.is_some())
        + units_count
        + distinct_ref_terms
        + fixed_extra;
    let k = n as usize + 1;
    if cand_len < k {
        drop(refs);
        guard.release_to(found.held_bytes());
        return true;
    }
    let subsets = if predecessor_only || fixed.is_some() {
        choose(cand_len - 1, k - 1)
    } else {
        choose(cand_len, k)
    };
    let payload = subsets.saturating_mul(k * (k - 1) / 2 + k + 1);
    if k > AT_MOST_WIDEST || subsets > AT_MOST_SUBSETS || payload > AT_MOST_PAYLOAD {
        if tracing() {
            eprintln!(
                "TR OVER {} q={q} k={k} cands={cand_len} subsets={subsets} payload={payload}",
                tr_ctx(st, false),
            );
        }
        found.over = true;
        drop(refs);
        guard.release_to(found.held_bytes());
        return true;
    }

    // 5. Admit and build exact-capacity `cands` metadata buffer; keep `setup_bytes` admitted
    //    until both `cands` and `refs` are dropped.
    let Some(cands_bytes) = cand_len.checked_mul(size_of::<AtMostCand>()) else {
        drop(refs);
        guard.release_to(found.held_bytes());
        guard.speculative_overflow();
        return false;
    };
    let Some(setup_bytes) = refs_bytes.checked_add(cands_bytes) else {
        drop(refs);
        guard.release_to(found.held_bytes());
        guard.speculative_overflow();
        return false;
    };
    let Some(need_setup) = found.held_bytes().checked_add(setup_bytes) else {
        drop(refs);
        guard.release_to(found.held_bytes());
        guard.speculative_overflow();
        return false;
    };
    if !guard.ensure_admitted(need_setup) {
        drop(refs);
        guard.release_to(found.held_bytes());
        return false;
    }

    let mut cands: Vec<AtMostCand> = Vec::with_capacity(cand_len);
    if let Some(i) = has_y {
        cands.push(AtMostCand {
            term: RTerm::Y,
            kind: CandKind::Y(i),
            count: 1,
            bytes: size_of::<Side>() + size_of::<Lit>(),
        });
    }
    if let Some((a, count, bytes)) = self_cand {
        cands.push(AtMostCand {
            term: RTerm::X,
            kind: CandKind::SelfX(a),
            count,
            bytes,
        });
    }
    let fun_start = cands.len();
    if rf_possible && q < dx.base {
        let below = dx.below.get(q as usize).map_or(&[][..], |v| v.as_slice());
        let mut push_unit = |e: Ex| {
            if fixed.is_some_and(|(g, _)| g == RTerm::Fx(e)) {
                cands.push(AtMostCand {
                    term: RTerm::Fx(e),
                    kind: CandKind::Fixed,
                    count: 1,
                    bytes: fixed_bytes,
                });
            } else {
                cands.push(AtMostCand {
                    term: RTerm::Fx(e),
                    kind: CandKind::Unit,
                    count: 1,
                    bytes: size_of::<Side>(),
                });
            }
        };
        if below.len() <= st.subs.len() {
            for &e in below {
                if st.subs.contains(&e) && into_nominal(ix, e).is_none() {
                    push_unit(e);
                }
            }
        } else {
            for &e in &st.subs {
                if role_of(ix, e).is_some_and(|r| ix.roles.sub(r, q))
                    && into_nominal(ix, e).is_none()
                {
                    push_unit(e);
                }
            }
        }
    }
    if !refs.is_empty()
        && let Some(d) = dl(st)
    {
        let mut start = 0usize;
        while start < refs.len() {
            let f = refs[start].0;
            let mut end = start + 1;
            while end < refs.len() && refs[end].0 == f {
                end += 1;
            }
            let count = end - start;
            let mut sides_bytes = 0usize;
            let mut group_overflow = false;
            for &(_, ci, l) in &refs[start..end] {
                let cl = &d.store.clauses[ci as usize].c;
                let Some(sb) = side_parts_bytes(&empty_side, cl.body(), cl.head(), Some(l), None)
                    .and_then(|b| sides_bytes.checked_add(b))
                else {
                    group_overflow = true;
                    break;
                };
                sides_bytes = sb;
            }
            let group_bytes = if group_overflow {
                None
            } else {
                count
                    .checked_mul(size_of::<Side>())
                    .and_then(|b| b.checked_add(sides_bytes))
            };
            let Some(bytes) = group_bytes else {
                drop(cands);
                drop(refs);
                guard.release_to(found.held_bytes());
                guard.speculative_overflow();
                return false;
            };
            cands.push(AtMostCand {
                term: f,
                kind: CandKind::Refs(start, end),
                count,
                bytes,
            });
            start = end;
        }
    }
    if let Some((g, _)) = fixed
        && !fixed_in_units
    {
        cands.push(AtMostCand {
            term: g,
            kind: CandKind::Fixed,
            count: 1,
            bytes: fixed_bytes,
        });
    }
    cands[fun_start..].sort_unstable_by_key(|c| c.term);
    let must = fixed.map(|(g, _)| {
        fun_start
            + cands[fun_start..]
                .binary_search_by_key(&g, |c| c.term)
                .expect("fixed candidate")
    });
    debug_assert_eq!(cands.len(), cand_len);
    debug_assert_eq!(cands.capacity(), cand_len);

    // 6. Admit each product before constructing its equalities and premise lists.
    let mut pick = [0usize; AT_MOST_WIDEST];
    for (idx, slot) in pick[..k].iter_mut().enumerate() {
        *slot = idx;
    }
    // In a predecessor replay, leave the y candidate at position zero.
    let first_movable = usize::from(predecessor_only);
    let mut ok = true;
    'subsets: loop {
        if guard.stopped() {
            ok = false;
            break;
        }
        let cur = &pick[..k];
        if must.is_none_or(|m| cur.contains(&m)) {
            let mut max_len = holder_count;
            let mut prod_bytes = (1 + k)
                .checked_mul(size_of::<Vec<Side>>())
                .and_then(|b| b.checked_add(holder_bytes));
            for &i in cur {
                max_len = max_len.max(cands[i].count);
                prod_bytes = prod_bytes.and_then(|b| b.checked_add(cands[i].bytes));
            }
            let Some(eqs_len) = extra.len().checked_add(k * (k - 1) / 2) else {
                guard.speculative_overflow();
                ok = false;
                break;
            };
            let Some(prod_bytes) =
                prod_bytes.and_then(|b| b.checked_add(side_exact_bytes(0, eqs_len)?))
            else {
                guard.speculative_overflow();
                ok = false;
                break;
            };
            let prune_scratch = if max_len < 2 {
                0
            } else {
                let Some(ps) = max_len.checked_mul(PRUNE_SCRATCH_ELEM) else {
                    guard.speculative_overflow();
                    ok = false;
                    break;
                };
                ps
            };
            if !found.reserve_prod_admitted(prod_bytes, prune_scratch, setup_bytes, guard) {
                ok = false;
                break;
            }
            let mut head = Vec::with_capacity(eqs_len);
            head.extend(extra.iter().map(|&a| Lit::x(a)));
            for (a, &i) in cur.iter().enumerate() {
                for &j in &cur[a + 1..] {
                    let made = match (cands[i].term, cands[j].term) {
                        // a run without the root packs f(x) ≈ x
                        (RTerm::X, RTerm::Fx(f)) | (RTerm::Fx(f), RTerm::X)
                            if dx.root.is_none() =>
                        {
                            Some(Lit::eq(Term::Fun(f), Term::X))
                        }
                        (s, t) => admit_lit(XLit::Eq(s, t), |r| dx.inv(ix, r), guard),
                    };
                    let Some(Made::Lit(l)) = made else {
                        debug_assert!(
                            made.is_none(),
                            "distinct neighbours give an equality literal"
                        );
                        ok = false;
                        break 'subsets;
                    };
                    head.push(l);
                }
            }

            let mut lists = Vec::with_capacity(1 + k);
            let mut h_list = Vec::with_capacity(holder_count);
            for_each_holder(st, holder, |pb, ph, without| {
                h_list.push(merge_parts(&empty_side, pb, ph, without, None));
                true
            });
            lists.push(h_list);
            let store = dl(st).map(|d| &d.store);
            for &i in cur {
                let list = match cands[i].kind {
                    CandKind::Y(inv_q) => vec![(vec![Lit::ry(inv_q)], Vec::new())],
                    CandKind::SelfX(a) => {
                        let mut v = Vec::with_capacity(cands[i].count);
                        let meter = Meter::checks();
                        let out = &*guard;
                        let visited = for_each_partner_x_read(st, out, &meter, a, |pb, ph, w| {
                            let Some(side) = super::dl_root::merge_parts_read(
                                &meter,
                                out,
                                &empty_side,
                                pb,
                                ph,
                                w,
                                None,
                            ) else {
                                return false;
                            };
                            v.push(side);
                            true
                        });
                        if !visited {
                            ok = false;
                            break 'subsets;
                        }
                        v
                    }
                    CandKind::Unit => vec![unit()],
                    CandKind::Fixed => {
                        // a fixed premise can be wide, such as a diagonal that arrives last,
                        // so it is copied in spans of the activation's meter
                        let (_, p) = fixed.expect("fixed candidate");
                        let meter = Meter::checks();
                        let Some(side) = super::dl_root::merge_parts_read(
                            &meter,
                            &*guard,
                            &empty_side,
                            &p.0,
                            &p.1,
                            None,
                            None,
                        ) else {
                            ok = false;
                            break 'subsets;
                        };
                        vec![side]
                    }
                    CandKind::Refs(start, end) => {
                        let store = store.expect("dl store for role refs");
                        let mut v = Vec::with_capacity(end - start);
                        for &(_, ci, l) in &refs[start..end] {
                            let cl = &store.clauses[ci as usize].c;
                            v.push(merge_parts(
                                &empty_side,
                                cl.body(),
                                cl.head(),
                                Some(l),
                                None,
                            ));
                        }
                        v
                    }
                };
                lists.push(list);
            }
            let base = (Vec::new(), head);
            debug_assert_eq!(
                prod_inner_bytes(lists.capacity(), &lists, &base),
                prod_bytes
            );
            found.products(lists, base);
            guard.release_to(found.held_bytes() + setup_bytes);
        }
        // the next subset in lexicographic order
        let m = cands.len();
        let mut i = k;
        let mut done = false;
        loop {
            if i == first_movable {
                done = true;
                break;
            }
            i -= 1;
            if pick[i] < m - k + i {
                pick[i] += 1;
                for j in i + 1..k {
                    pick[j] = pick[j - 1] + 1;
                }
                break;
            }
        }
        if done {
            break;
        }
    }
    drop(cands);
    drop(refs);
    guard.release_to(found.held_bytes());
    ok
}

/// The most subsets one application of the at-most rule makes before the run passes its
/// bound on derived conclusions instead.
pub(super) const AT_MOST_SUBSETS: usize = 1 << 14;

/// The most literals and premise lists the products of one application of the at-most
/// rule hold before the run passes its bound on derived conclusions instead.
pub(super) const AT_MOST_PAYLOAD: usize = 1 << 16;

/// The most terms one application of the at-most rule equates: past it each conclusion has
/// more than 66 equalities, whose Eq and Factor inferences no context finishes, and the
/// run passes its bound on derived conclusions instead.
pub(super) const AT_MOST_WIDEST: usize = 12;

/// The number of k-element subsets of n, saturating.
pub(super) fn choose(n: usize, k: usize) -> usize {
    if k > n {
        return 0;
    }
    let k = k.min(n - k);
    let mut c: usize = 1;
    for i in 0..k {
        c = match c.checked_mul(n - i) {
            Some(x) => x / (i + 1),
            None => return usize::MAX,
        };
    }
    c
}

/// The rules of a new premise `prem` of `s(x, f(x))`: the universals over f, the at-most
/// restrictions that count f, the qualified roles' clauses `S(z, x) ∧ B(x) → S_B(z, x)`
/// with z ↦ f(x), and the disjoint roles.
fn on_rl<S: Sink>(
    ix: &Index,
    st: &State,
    f: Ex,
    s: Role,
    prem: &Side,
    found: &mut Found,
    guard: &mut Guard<'_, S>,
) -> bool {
    found.rule = "onrl";
    let dx = dix(ix);
    if !univ_over(ix, st, f, s, prem, found, guard) {
        return false;
    }
    if !dx.counting {
        return true;
    }
    if !at_most_edge(ix, st, s, RTerm::Fx(f), None, prem, found, guard) {
        return false;
    }
    found.rule = "qual";
    if !dx
        .qualifiers_for_role(ix, s)
        .all_rows(&dx.quals, |row, &(r, b)| {
            let q = dx.base + 2 * row as Role;
            let Some(i) = dx.inv(ix, r) else { return true };
            !dx.sub(ix, s, i)
                || for_each_partner_x(st, b, |pb, ph, without| {
                    let add = Some(Lit::rl(f, q ^ 1));
                    let Some(bytes) = side_parts_bytes(prem, pb, ph, without, add) else {
                        guard.speculative_overflow();
                        return false;
                    };
                    found.push_admitted(bytes, || merge_parts(prem, pb, ph, without, add), guard)
                })
        })
    {
        return false;
    }
    on_rl_rdis(ix, st, f, s, prem, found, guard)
}

/// Role-disjointness clash checks for a new premise `prem` of `s(x, f(x))`.
fn on_rl_rdis<S: Sink>(
    ix: &Index,
    st: &State,
    f: Ex,
    s: Role,
    prem: &Side,
    found: &mut Found,
    guard: &mut Guard<'_, S>,
) -> bool {
    let dx = dix(ix);
    found.rule = "rdis";
    if !dx.rdis.is_empty() && dx.rdis.participates(s) {
        let meter = Meter::checks();
        if st.subs.contains(&f)
            && let Some(r) = role_of(ix, f)
        {
            let Some(unit_clash) = dx.rdis.clashes_polled(s, r, |w| meter.read_mut(w, guard))
            else {
                return false;
            };
            if unit_clash {
                let Some(bytes) = side_parts_bytes(prem, &[], &[], None, None) else {
                    guard.speculative_overflow();
                    return false;
                };
                return found.push_admitted(
                    bytes,
                    || merge_parts(prem, &[], &[], None, None),
                    guard,
                );
            }
        }
        if let Some(d) = dl(st) {
            let guard_cell = std::cell::RefCell::new(guard);
            let ok = d.store.for_each_over_metered(
                f,
                |w| meter.read_mut(w, *guard_cell.borrow_mut()),
                |i, l| {
                    if l.kind() != RL {
                        return true;
                    }
                    let Some(is_clash) = dx.rdis.clashes_polled(s, l.atom(), |w| {
                        meter.read_mut(w, *guard_cell.borrow_mut())
                    }) else {
                        return false;
                    };
                    if !is_clash {
                        return true;
                    }
                    let cl = &d.store.clauses[i as usize].c;
                    let Some(bytes) = side_parts_bytes(prem, cl.body(), cl.head(), Some(l), None)
                    else {
                        guard_cell.borrow_mut().speculative_overflow();
                        return false;
                    };
                    found.push_admitted(
                        bytes,
                        || merge_parts(prem, cl.body(), cl.head(), Some(l), None),
                        *guard_cell.borrow_mut(),
                    )
                },
            );
            if !ok {
                return false;
            }
        }
    }
    true
}

/// An edge from x arrived after the holder or the other neighbours. `edge` is the
/// premise's literal for a rooted edge to a ground term.
#[allow(clippy::too_many_arguments)]
fn at_most_edge<S: Sink>(
    ix: &Index,
    st: &State,
    s: Role,
    term: RTerm,
    edge: Option<Lit>,
    prem: &Side,
    found: &mut Found,
    guard: &mut Guard<'_, S>,
) -> bool {
    let dx = dix(ix);
    if !dx
        .maxima_for_role(ix, s)
        .all_rows(&dx.atmosts, |_, &(m, n, q)| {
            !dx.sub(ix, s, q)
                || at_most(
                    ix,
                    st,
                    n,
                    q,
                    Holder::Class(m),
                    Some(AtMostFixed::Edge(term, prem, edge)),
                    &[],
                    found,
                    guard,
                )
        })
    {
        return false;
    }
    // item 728 / item 896 (R4) lazy clauses, with the new premise fixed in the product
    dx.lazy_for_role(ix, s)
        .all_rows(&dx.lazy, |_, (lguard, n, q, head)| {
            let holder = match *lguard {
                Some(g) => Holder::Class(g),
                None => Holder::Unit,
            };
            !dx.sub(ix, s, *q)
                || at_most(
                    ix,
                    st,
                    *n,
                    *q,
                    holder,
                    Some(AtMostFixed::Edge(term, prem, edge)),
                    head,
                    found,
                    guard,
                )
        })
}

/// The rules of a new premise `prem` of `b(x)` for the qualified roles `S_B` with B = b:
/// `S(z, x) ∧ b(x) → S_B(z, x)` with z ↦ y, which the body atom `S(y, x)` carries, and
/// with z ↦ f(x) for each premise of `S(f(x), x)`.
fn on_filler<S: Sink>(
    ix: &Index,
    st: &State,
    b: Ex,
    prem: &Side,
    found: &mut Found,
    guard: &mut Guard<'_, S>,
) -> bool {
    found.rule = "filler";
    let dx = dix(ix);
    let Some(qs) = dx.quals_of.get(&b) else {
        return true;
    };
    // Rooted Eq can supply role premises outside the implicit witness estimate.
    let mixed = dx.root.is_some();
    for &q in qs {
        let r = dx.quals[((q - dx.base) / 2) as usize].0;
        if dx.carries(r) || mixed {
            let Some(bytes) = side_exact_bytes(prem.0.len() + 1, prem.1.len() + 1) else {
                guard.speculative_overflow();
                return false;
            };
            if !found.push_admitted(
                bytes,
                || {
                    let mut pb = Vec::with_capacity(prem.0.len() + 1);
                    pb.extend_from_slice(&prem.0);
                    pb.push(Lit::ry(r));
                    let mut ph = Vec::with_capacity(prem.1.len() + 1);
                    ph.extend_from_slice(&prem.1);
                    ph.push(Lit::ry(q));
                    (pb, ph)
                },
                guard,
            ) {
                return false;
            }
        }
        if let Some(i) = dx.inv(ix, r) {
            for (f, ps) in partners_rf(ix, st, i, mixed) {
                for p in ps {
                    let add = Lit::rl(f, q ^ 1);
                    let Some(bytes) = side_parts_bytes(prem, &p.0, &p.1, None, Some(add)) else {
                        guard.speculative_overflow();
                        return false;
                    };
                    if !found.push_admitted(bytes, || merge_with_exact(prem, &p, add), guard) {
                        return false;
                    }
                }
            }
        }
    }
    true
}

/// The first predecessor makes the guarded counting cases outside `carries` relevant.
/// Replay the stored maxima, making only products that need the predecessor.
fn replay_counting_predecessor<S: Sink>(ix: &Index, st: &mut State, out: &mut S) {
    let dx = dix(ix);
    let maxima =
        dx.atmosts
            .iter()
            .map(|&(m, n, q)| (Holder::Class(m), n, q, &[][..]))
            .chain(dx.lazy.iter().map(|(m, n, q, head)| {
                (m.map_or(Holder::Unit, Holder::Class), *n, *q, head.as_ref())
            }));
    let mut guard = Guard::new(out);
    let mut found = Found::default();
    for (holder, n, q, head) in maxima {
        if guard.stopped()
            || dx.inv(ix, q).is_some_and(|i| !dx.carries(i))
                && !at_most(
                    ix,
                    st,
                    n,
                    q,
                    holder,
                    Some(AtMostFixed::Predecessor),
                    head,
                    &mut found,
                    &mut guard,
                )
        {
            mark_interrupted(st);
            return;
        }
    }
    drain_admitted(ix, st, found, &mut guard);
}

/// `l` with its successor term f(x) replaced by t, the Eq rule's conclusion literal.
/// `x ≈ y` and `x ≉ y` have no packed form, and [`paramodulate`] interns them.
fn rewrite(ix: &Index, dx: &DlIx, l: Lit, t: Term) -> Option<Made> {
    Some(match (l.kind(), t) {
        (F, Term::Fun(g)) => Made::Lit(Lit::f(g, l.atom())),
        (F, Term::Y) => Made::Lit(Lit::y(l.atom())),
        // f(x) ≈ x (item 1450)
        (F, Term::X) => Made::Lit(Lit::x(l.atom())),
        (RL, Term::Fun(g)) => Made::Lit(Lit::rl(g, l.atom())),
        // s(x, y) is s⁻(y, x)
        (RL, Term::Y) => Made::Lit(Lit::ry(dx.inv(ix, l.atom())?)),
        // s(x, x) is the diagonal of s
        (RL, Term::X) => Made::Lit(Lit::x(diagonal(ix, l.atom())?)),
        (EQ, t) if Lit::packs(t, l.term()) => Lit::eq(t, l.term()),
        (NE, t) if Lit::packs(t, l.term()) => Lit::ne(t, l.term()),
        _ => return None,
    })
}

/// The general form of the equality or inequality of two terms of a run without the
/// root, for the pair `x` and `y` that has no packed form.
fn pair_xlit(kind: u64, a: Term, b: Term) -> XLit {
    let t = |t: Term| match t {
        Term::Y => RTerm::Y,
        Term::X => RTerm::X,
        Term::Fun(g) => RTerm::Fx(g),
    };
    if kind == EQ {
        XLit::Eq(t(a), t(b))
    } else {
        XLit::Ne(t(a), t(b))
    }
}

/// The equality or inequality of two terms, packed when it can be and interned otherwise.
/// `None` when the interning is not admitted.
fn pair_lit<S: Sink>(
    ix: &Index,
    kind: u64,
    a: Term,
    b: Term,
    guard: &mut Guard<'_, S>,
) -> Option<Made> {
    if Lit::packs(a, b) {
        return Some(if kind == EQ {
            Lit::eq(a, b)
        } else {
            Lit::ne(a, b)
        });
    }
    let dx = dix(ix);
    admit_lit(pair_xlit(kind, a, b), |s| dx.inv(ix, s), guard)
}

/// The Eq rule of a premise `c1` with maximal `f(x) ≈ t` into a premise `c2` with the
/// maximal literal `l2` over f(x).
#[allow(clippy::too_many_arguments)]
fn paramodulate<S: Sink>(
    ix: &Index,
    dx: &DlIx,
    c1: &Side,
    t: Term,
    c2: &Side,
    l2: Lit,
    found: &mut Found,
    guard: &mut Guard<'_, S>,
) -> bool {
    found.rule = "param";
    // x and y have no packed pair in either role: f(x) ≈ x into f(x) ≈ y, and f(x) ≈ y
    // into f(x) ≈ x or f(x) ≉ x
    let made = match l2.kind() {
        EQ | NE if !Lit::packs(t, l2.term()) => {
            let Some(m) = pair_lit(ix, l2.kind(), t, l2.term(), guard) else {
                return false;
            };
            Some(m)
        }
        _ => rewrite(ix, dx, l2, t),
    };
    match made {
        Some(Made::Lit(l)) => {
            let Some(bytes) = side_parts_bytes(c1, &c2.0, &c2.1, None, Some(l)) else {
                guard.speculative_overflow();
                return false;
            };
            found.push_admitted(bytes, || merge_with_exact(c1, c2, l), guard)
        }
        Some(Made::False) => {
            let Some(bytes) = side_parts_bytes(c1, &c2.0, &c2.1, None, None) else {
                guard.speculative_overflow();
                return false;
            };
            found.push_admitted(bytes, || merge_exact(c1, c2), guard)
        }
        Some(Made::True) | None => true,
    }
}

/// The literals over f(x) that a unit existential restriction f holds, its role and its
/// successor's core, as premises in place.
fn unit_lits(ix: &Index, dx: &DlIx, st: &State, f: Ex, out: &mut Vec<Lit>) {
    out.clear();
    if !st.subs.contains(&f) {
        return;
    }
    if let Some(r) = role_of(ix, f) {
        out.push(Lit::rl(f, r));
    }
    if let Some(core) = dx.cores.get(&f) {
        out.extend(core.iter().filter(|&&a| a != TOP).map(|&a| Lit::f(f, a)));
    }
}

/// The Eq and Factor rules of a new premise `prem` with maximal `f(x) ≈ t`: it rewrites
/// every premise whose maximal literal is over f(x), the units in place among them, and
/// factors the other equalities of f(x) in its own head. `me` is its own id, which it
/// does not rewrite.
fn on_eq<S: Sink>(
    ix: &Index,
    st: &State,
    me: Option<u32>,
    l: Lit,
    prem: &Side,
    found: &mut Found,
    guard: &mut Guard<'_, S>,
) -> bool {
    found.rule = "oneq";
    let dx = dix(ix);
    let f = l.fun();
    let t = l.term();
    let mut us = Vec::new();
    unit_lits(ix, dx, st, f, &mut us);
    for &u in &us {
        if !paramodulate(ix, dx, prem, t, &unit(), u, found, guard) {
            return false;
        }
    }
    if let Some(d) = dl(st) {
        for (i, l2) in d.store.over(f) {
            if Some(i) == me {
                continue;
            }
            let c2 = side(&d.store.clauses[i as usize].c, l2);
            if !paramodulate(ix, dx, prem, t, &c2, l2, found, guard) {
                return false;
            }
        }
    }
    // Factor: Γ → Δ ∨ f ≈ u ∨ f ≈ t gives Γ → Δ ∨ u ≉ t ∨ f ≈ t
    for &o in &prem.1 {
        if o.kind() == EQ && o.fun() == f {
            let Some(ne) = pair_lit(ix, NE, o.term(), t, guard) else {
                return false;
            };
            let extra_lit = match ne {
                Made::Lit(n) => Some(n),
                Made::False => None,
                Made::True => continue,
            };
            let h_len =
                prem.1.iter().filter(|&&m| m != o).count() + 1 + usize::from(extra_lit.is_some());
            let Some(bytes) = side_exact_bytes(prem.0.len(), h_len) else {
                guard.speculative_overflow();
                return false;
            };
            if !found.push_admitted(
                bytes,
                || {
                    let mut h = Vec::with_capacity(h_len);
                    h.extend(prem.1.iter().copied().filter(|&m| m != o));
                    h.push(l);
                    if let Some(n) = extra_lit {
                        h.push(n);
                    }
                    (prem.0.clone(), h)
                },
                guard,
            ) {
                return false;
            }
        }
    }
    true
}

/// The Eq rule of a new premise `prem` with the maximal literal `l2` over f(x), not an
/// equality: each premise with a maximal equality of f(x) rewrites it.
fn into_eq<S: Sink>(
    ix: &Index,
    st: &State,
    me: Option<u32>,
    l2: Lit,
    prem: &Side,
    found: &mut Found,
    guard: &mut Guard<'_, S>,
) -> bool {
    found.rule = "intoeq";
    let dx = dix(ix);
    let Some(d) = dl(st) else { return true };
    for (i, l) in d.store.over(l2.fun()) {
        if l.kind() != EQ || Some(i) == me {
            continue;
        }
        let c1 = side(&d.store.clauses[i as usize].c, l);
        if !paramodulate(ix, dx, &c1, l.term(), prem, l2, found, guard) {
            return false;
        }
    }
    true
}

/// A new unit `→ d(x)`, after the EL rules: Hyper with the clauses of case analysis and
/// with the stored clauses, the universals over the successors and the predecessor, the
/// universals over a new successor, the propagations to the registered predecessors, and
/// the counting rules of a holder, a filler or a new successor.
pub fn sub<S: Sink>(ix: &Index, me: Ex, st: &mut State, d: Ex, out: &mut S) {
    if dl(st).is_some_and(|x| x.neg.binary_search(&d).is_ok()) {
        out.me(Concl::Sub(BOTTOM));
        return;
    }
    if d == me && tracing() {
        // the trace's context label joined to the context's id
        eprintln!(
            "TR CTX {} me={me} {}",
            tr_ctx(st, false),
            tr(ix, &out.dl().lits, &[Lit::x(me)])
        );
    }
    let dx = dix(ix);
    let roles = &ix.roles;
    let mut found_guard = Guard::new(out);
    let mut found = Found::default();
    let unit = unit();
    if let Some(ids) = dx.by_body.get(&d)
        && !hyper_x(ix, st, ids, d, &unit, &mut found, &mut found_guard)
    {
        mark_interrupted(st);
        return;
    }
    let h = ix.head(d);
    let meter = Meter::checks();
    if dl(st).is_some() {
        // the stored clauses meet d in conjunctions and disjointness
        let rooted = dx.root.is_some();
        for &(p, k) in ix.conj_of(h) {
            if rooted && !meter.read(1, &found_guard) {
                mark_interrupted(st);
                return;
            }
            if rooted && head_x_holds(st, k) {
                continue;
            }
            let Some(k_kept) = (if rooted {
                head_x_kept_metered(ix, dx, st, k, &meter, &found_guard)
            } else {
                Some(false)
            }) else {
                mark_interrupted(st);
                return;
            };
            let k_lit = Lit::x(k);
            if !st.subs.contains(&p) {
                let ok = if rooted {
                    for_each_partner_x_metered(
                        st,
                        &mut found_guard,
                        &meter,
                        p,
                        |pb, ph, without, found_guard| {
                            if k_kept && pb.binary_search(&k_lit).is_ok() {
                                return true;
                            }
                            if without.is_some() && p == k {
                                match premise_stable_metered(
                                    ix,
                                    dx,
                                    st,
                                    pb,
                                    ph,
                                    &meter,
                                    &*found_guard,
                                ) {
                                    Some(true) => return true,
                                    Some(false) => {}
                                    None => return false,
                                }
                            }
                            let add = Some(k_lit);
                            let Some(bytes) = side_parts_bytes(&unit, pb, ph, without, add) else {
                                found_guard.speculative_overflow();
                                return false;
                            };
                            found.push_admitted(
                                bytes,
                                || merge_parts(&unit, pb, ph, without, add),
                                found_guard,
                            )
                        },
                    )
                } else {
                    for_each_partner_x(st, p, |pb, ph, without| {
                        let add = Some(k_lit);
                        let Some(bytes) = side_parts_bytes(&unit, pb, ph, without, add) else {
                            found_guard.speculative_overflow();
                            return false;
                        };
                        found.push_admitted(
                            bytes,
                            || merge_parts(&unit, pb, ph, without, add),
                            &mut found_guard,
                        )
                    })
                };
                if !ok {
                    mark_interrupted(st);
                    return;
                }
            }
        }
        for &set in ix.disjoint_of(h) {
            for &m in &dx.sets[set as usize] {
                if m != d
                    && !st.subs.contains(&m)
                    && !for_each_partner_x(st, m, |pb, ph, without| {
                        let Some(bytes) = side_parts_bytes(&unit, pb, ph, without, None) else {
                            found_guard.speculative_overflow();
                            return false;
                        };
                        found.push_admitted(
                            bytes,
                            || merge_parts(&unit, pb, ph, without, None),
                            &mut found_guard,
                        )
                    })
                {
                    mark_interrupted(st);
                    return;
                }
            }
        }
        // the stored clauses that d, or the successor by d, satisfies are redundant
        let x = ds(st);
        x.store.kill_head(Lit::x(d));
        if let Node::Exist(r, _) = h.node {
            x.store.kill_head(Lit::rl(d, r));
            for &s in roles.sup.get(r as usize).map_or(&[][..], |v| v.as_slice()) {
                if s != r {
                    x.store.kill_head(Lit::rl(d, s));
                }
            }
            if let Some(core) = dx.cores.get(&d) {
                for &a in core.iter() {
                    x.store.kill_head(Lit::f(d, a));
                }
            }
        }
    }
    // a universal: the propagation over the backward links, as for a negative
    // existential restriction
    if let Node::Forall(t, c) = h.node
        && let Some(i) = roles.inv(t)
    {
        st.props.push((i, c));
        if !found_guard.defer() {
            for (r, srcs) in &st.back {
                if roles.sub(*r, i) {
                    for &e in &srcs.list {
                        found_guard.send(e, Concl::Sub(c));
                    }
                }
            }
        }
    }
    let mut ps: Vec<(Role, Ex)> = Vec::new();
    alls(ix, d, &mut ps);
    let use_virt = virt_univ_enabled(dx, &found_guard);
    if use_virt && ps.len() > 1 {
        ps.sort_unstable();
        ps.dedup();
    }
    for &(t, c) in &ps {
        if dx.root.is_some() && !meter.read(1, &found_guard) {
            mark_interrupted(st);
            return;
        }
        // over the successors
        if use_virt && dx.virt_univ_role_safe(t) {
            if c != TOP && t < dx.base && dx.reaches(t) && dx.carries(t) {
                if c == BOTTOM {
                    if !virt_record_ineligible_holder(st, t, c, None, &mut found_guard)
                        || !virt_materialize_ineligible_holder(
                            ix,
                            st,
                            t,
                            c,
                            &unit,
                            &mut found,
                            &mut found_guard,
                        )
                    {
                        return;
                    }
                } else if !virt_on_holder(
                    ix,
                    st,
                    t,
                    c,
                    VirtHolderPrem::Unit,
                    &mut found,
                    &mut found_guard,
                ) {
                    return;
                }
            }
        } else if !(dx.root.is_some() && c == TOP) {
            for (e, prems) in partners_rf(ix, st, t, false) {
                if dx.root.is_some() && !meter.read(1, &found_guard) {
                    mark_interrupted(st);
                    return;
                }
                let add = Lit::f(e, c);
                if dx.root.is_some() && holds_succ(ix, dx, st, add) {
                    continue;
                }
                for p in prems {
                    let Some(bytes) = side_parts_bytes(&p, &[], &[], None, Some(add)) else {
                        found_guard.speculative_overflow();
                        mark_interrupted(st);
                        return;
                    };
                    if !found.push_admitted(bytes, || with_exact(&p, add), &mut found_guard) {
                        mark_interrupted(st);
                        return;
                    }
                }
            }
        }
        // over the registered predecessors, and with counting the backward links whose
        // role is not below t⁻, whose sources can hold other roles over this context
        if let Some(i) = roles.inv(t) {
            props_to_dpreds(ix, me, st, i, c, &mut found_guard);
        }
    }
    if dx.counting {
        if let Some(card) = dx.card.as_deref() {
            match algebraic_card(ix, card, st, d, &mut found, &mut found_guard) {
                AlgebraicOutcome::Continue => {}
                AlgebraicOutcome::Clash => {
                    found_guard.release_to(0);
                    return;
                }
                AlgebraicOutcome::Stopped => {
                    mark_interrupted(st);
                    return;
                }
            }
        }
        if let Some(&(n, q)) = dx.atmost.get(&d)
            && !at_most(
                ix,
                st,
                n,
                q,
                Holder::Unit,
                None,
                &[],
                &mut found,
                &mut found_guard,
            )
        {
            mark_interrupted(st);
            return;
        }
        if let Some(ids) = dx.lazy_by_guard.get(&d) {
            for &id in ids {
                let (_, n, q, ref head) = dx.lazy[id as usize];
                if !at_most(
                    ix,
                    st,
                    n,
                    q,
                    Holder::Unit,
                    None,
                    head,
                    &mut found,
                    &mut found_guard,
                ) {
                    mark_interrupted(st);
                    return;
                }
            }
        }
        if !on_filler(ix, st, d, &unit, &mut found, &mut found_guard) {
            mark_interrupted(st);
            return;
        }
        if !at_most_self(ix, st, d, &unit, &mut found, &mut found_guard) {
            mark_interrupted(st);
            return;
        }
    }
    // an existential restriction: its role and core over the new successor term are
    // premises in place
    // a restriction into a singleton has no successor term (item 822)
    if let Node::Exist(r, _) = h.node
        && into_nominal(ix, d).is_none()
    {
        if use_virt && dx.virt_univ_role_safe(r) {
            let v1 = h.succ;
            let v2 = dl(st).and_then(|x| x.edge_target(d)).filter(|&w| w != v1);
            if !virt_on_edge(
                ix,
                st,
                d,
                VirtRolePrem::Unit(r),
                v1,
                v2,
                &unit,
                &mut found,
                &mut found_guard,
            ) {
                return;
            }
            if dx.counting && !on_rl_rdis(ix, st, d, r, &unit, &mut found, &mut found_guard) {
                mark_interrupted(st);
                return;
            }
        } else if !on_rl(ix, st, d, r, &unit, &mut found, &mut found_guard) {
            mark_interrupted(st);
            return;
        }
        if late_rules(dx) {
            late(
                ix,
                me,
                st,
                d,
                h.succ,
                "unit",
                false,
                &mut found,
                &mut found_guard,
            );
            if found_guard.stopped() {
                mark_interrupted(st);
                return;
            }
            // a restriction that had an edge before it became a unit reaches that
            // successor too, now with the unit's premises
            let w = dl(st).and_then(|x| x.edge_target(d));
            if let Some(w) = w.filter(|&w| w != h.succ) {
                late(
                    ix,
                    me,
                    st,
                    d,
                    w,
                    "unit-edge",
                    true,
                    &mut found,
                    &mut found_guard,
                );
                if found_guard.stopped() {
                    mark_interrupted(st);
                    return;
                }
            }
        }
        if dx.counting && dx.root.is_none() {
            let mut us = Vec::new();
            unit_lits(ix, dx, st, d, &mut us);
            for &l in &us {
                if !into_eq(ix, st, None, l, &unit, &mut found, &mut found_guard) {
                    mark_interrupted(st);
                    return;
                }
            }
        }
    }
    if dx.root.is_none() && !holder_ne(ix, d, &unit, &mut found, &mut found_guard) {
        mark_interrupted(st);
        return;
    }
    if dx.root.is_some() {
        if !rooted_unit(ix, me, st, d, &mut found, &mut found_guard) {
            mark_interrupted(st);
            return;
        }
        // the EL successor of a unit existential restriction takes the ground markers,
        // unless the restriction names its constant
        if let Node::Exist(..) = h.node
            && into_nominal(ix, d).is_none()
        {
            super::dl_root::new_succ(st, h.succ, &mut found_guard);
        }
    }
    drain_admitted(ix, st, found, &mut found_guard);
}

/// The rules of a rooted run on a new premise `prem` whose maximal literal is `l` in a
/// context other than the root: `N_u(x) → x ≈ u`, the differing successor terms of a
/// minimum's holder, and the equality rules.
#[allow(clippy::too_many_arguments)]
fn rooted_max<S: Sink>(
    ix: &Index,
    me: Ex,
    st: &State,
    l: Lit,
    prem: &Side,
    found: &mut Found,
    guard: &mut Guard<'_, S>,
    sel: bool,
    gbody: bool,
    sel_x: bool,
) -> bool {
    let dx = dix(ix);
    if l.kind() == X && !sel_x && !rooted_hyper(ix, l.atom(), prem, found, guard) {
        return false;
    }
    if l.kind() == X && !super::dl_root::univ_from_x(ix, st, l.atom(), prem, found, guard) {
        return false;
    }
    if dx.counting && matches!(l.kind(), X | Y | F) {
        let inv = |s| dx.inv(ix, s);
        if let super::dl_clause::XLit::Atom(a, t) = guard.dl().lits.view(l, inv)
            && !super::dl_root::count::on_filler(ix, st, a, t, prem, gbody, found, guard)
        {
            return false;
        }
    }
    if dx.counting && l.kind() == XL {
        let inv = |s| dx.inv(ix, s);
        if let Some((s, t)) = super::dl_root::count::local_edge(guard.dl().lits.view(l, inv), inv)
            && !at_most_edge(ix, st, s, t, Some(l), prem, found, guard)
        {
            return false;
        }
    }
    let q = super::dl_eq::Eqs {
        ix,
        dx,
        root: false,
        query: query_of(ix, me),
    };
    q.on_max(st, l, prem, found, guard, sel, gbody)
}

/// The named class whose context `me` is, which is a query context of the journal with that
/// class as its core atom, or `None` for a hypothetical successor or the root. The context
/// of `owl:Thing` is the query context of `⊤ ⊑ C`, so its named-class atoms over a constant
/// are rewritten back over x as well (item 1070).
fn query_of(ix: &Index, me: Ex) -> Option<Ex> {
    (me == TOP || matches!(ix.head(me).node, Node::Class(_))).then_some(me)
}

#[cfg(test)]
thread_local! {
    static NEG_EXIST_TEST: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

/// Runs `f` with [`negative_exist_inert`] forced on or off on the current thread, for the
/// comparisons of the tests.
#[cfg(test)]
pub(crate) fn with_negative_exist_inert<R>(on: bool, f: impl FnOnce() -> R) -> R {
    struct Reset(Option<bool>);
    impl Drop for Reset {
        fn drop(&mut self) {
            NEG_EXIST_TEST.with(|c| c.set(self.0));
        }
    }
    let prev = NEG_EXIST_TEST.with(|c| c.replace(Some(on)));
    let _reset = Reset(prev);
    f()
}

/// Whether a conditional clause in a rooted run skips unfolding an existential
/// restriction with no positive occurrence (F24, item 1705).
#[inline]
pub(super) fn negative_exist_inert() -> bool {
    #[cfg(test)]
    if let Some(v) = NEG_EXIST_TEST.with(|c| c.get()) {
        return v;
    }
    true
}

#[cfg(test)]
thread_local! {
    static NAMED_TOTAL_TEST: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

/// Runs `f` with the order of [`named_total_order`] forced on or off for the contexts that
/// are no query context, on the current thread, for the comparisons of the tests.
#[cfg(test)]
pub(crate) fn with_named_total<R>(on: bool, f: impl FnOnce() -> R) -> R {
    struct Reset(Option<bool>);
    impl Drop for Reset {
        fn drop(&mut self) {
            NAMED_TOTAL_TEST.with(|c| c.set(self.0));
        }
    }
    let prev = NAMED_TOTAL_TEST.with(|c| c.replace(Some(on)));
    let _reset = Reset(prev);
    f()
}

/// Whether context `me` of a rooted run ranks the named classes over x by id (F24, item
/// 1705). A context answers a query of the taxonomy or of the realization when it is the
/// context of a named class, of `owl:Thing` or of an individual's nominal, and there the
/// named classes stay incomparable, as Condition C2 of the journal's Theorem 2 asks. Every
/// other context, a hypothetical successor, the context of a fresh class or that of a
/// conjunction, answers no query, and the journal's Definition 3 lets it take its own
/// admissible order, in which a clause over several named classes has one maximal literal.
fn named_total_order(ix: &Index, me: Ex) -> bool {
    #[cfg(test)]
    if let Some(v) = NAMED_TOTAL_TEST.with(|c| c.get()) {
        return v && !named_query_context(ix, me);
    }
    !named_query_context(ix, me)
}

/// Whether context `me` answers a query of the taxonomy or the realization: the context of
/// a named class, of `owl:Thing` or of a nominal.
fn named_query_context(ix: &Index, me: Ex) -> bool {
    me == TOP || matches!(ix.head(me).node, Node::Class(_) | Node::Nominal(_))
}

/// The rules of a rooted run on a new unit `d(x)`, as [`rooted_max`] has them, with the
/// unit's literals in place: the atom, and an existential restriction's role and core.
fn rooted_unit<S: Sink>(
    ix: &Index,
    me: Ex,
    st: &State,
    d: Ex,
    found: &mut Found,
    guard: &mut Guard<'_, S>,
) -> bool {
    use super::dl_clause::{RTerm, XLit};
    let dx = dix(ix);
    let u = unit();
    if !rooted_hyper(ix, d, &u, found, guard) {
        return false;
    }
    if !super::dl_root::univ_from_x(ix, st, d, &u, found, guard) {
        return false;
    }
    let q = super::dl_eq::Eqs {
        ix,
        dx,
        root: false,
        query: query_of(ix, me),
    };
    let count = dx.counting;
    if count && !super::dl_root::count::on_filler(ix, st, d, RTerm::X, &u, false, found, guard) {
        return false;
    }
    if !q.on_unit(st, XLit::Atom(d, RTerm::X), found, guard) {
        return false;
    }
    // an existential restriction into a singleton names the constant, and its EL
    // successor's clauses do not come back over f(x) (item 822)
    if let Some((r, v)) = into_nominal(ix, d) {
        found.rule = "nomunit";
        let inv = |s| dx.inv(ix, s);
        for l in [
            XLit::Role(r, RTerm::X, RTerm::C(v)),
            XLit::Atom(ix.head(d).succ, RTerm::C(v)),
        ] {
            let Some(made) = admit_lit(l, inv, guard) else {
                return false;
            };
            if let Made::Lit(l) = made {
                let Some(bytes) = side_exact_bytes(0, 1) else {
                    guard.speculative_overflow();
                    return false;
                };
                if !found.push_admitted(bytes, || with_exact(&u, l), guard) {
                    return false;
                }
            }
        }
        return true;
    }
    if let Node::Exist(r, _) = ix.head(d).node {
        let f = RTerm::Fx(d);
        if !q.on_unit(
            st,
            XLit::Role(r, RTerm::X, f).canon(|s| dx.inv(ix, s)),
            found,
            guard,
        ) {
            return false;
        }
        for &a in dx.core(d) {
            if a != TOP
                && (!q.on_unit(st, XLit::Atom(a, f), found, guard)
                    || count
                        && !super::dl_root::count::on_filler(ix, st, a, f, &u, false, found, guard))
            {
                return false;
            }
        }
    }
    true
}

enum AlgebraicOutcome {
    Continue,
    Clash,
    Stopped,
}

struct GuardHooks<'a, 'b, S: Sink> {
    guard: &'a mut Guard<'b, S>,
    meter: &'a Meter,
}

impl<S: Sink> super::dl_card::SolveHooks for GuardHooks<'_, '_, S> {
    fn grow(&mut self, bytes: usize) -> bool {
        self.guard.admit_add(bytes)
    }
    fn release(&mut self, bytes: usize) {
        let want = self.guard.bytes().saturating_sub(bytes);
        self.guard.release_to(want);
    }
    fn poll_work(&mut self, units: usize) -> bool {
        !self.meter.read_mut(units.max(1), self.guard)
    }
}

/// Flushes partial unbilled algebraic solver reads into the per-activation `Sink::card_reads`
/// remainder for stepped runs (whose final activation remainders fold deterministically at
/// the step boundary in `saturate::Run::steps`) or directly into the shared `DlRun::card_reads`
/// accumulator for non-stepped and synthetic runs, billing completed `WORK_READS` conclusions.
fn finish_card_meter<S: Sink>(meter: Meter, guard: &mut Guard<'_, S>) -> bool {
    let carry = meter.unbilled.replace(0);
    if carry > 0 {
        let billed = if let Some(cell) = guard.card_reads() {
            let total = cell.get().saturating_add(carry);
            cell.set(total % WORK_READS);
            total / WORK_READS
        } else {
            let prev = guard.dl().card_reads.fetch_add(carry, Ordering::Relaxed);
            prev.saturating_add(carry)
                .checked_div(WORK_READS)
                .unwrap_or(0)
                .saturating_sub(prev / WORK_READS)
        };
        if billed > 0 {
            guard.worked(billed);
            return guard.go_on();
        }
    }
    !guard.stopped()
}

/// Ends the meter of a guarded dispatch ([`Bill::Guard`]): the reads that its checks did
/// not charge yet join the reads that earlier lookups left short of a conclusion, and
/// every [`WORK_READS`] of the sum charge one conclusion to the work bound and to the
/// dispatch's ledger. The rest waits for the next lookup in the activation's count
/// ([`Sink::guard_reads`]), which the saturation folds into the run's as the activation or
/// its step ends, and in the run's count for a sink that keeps none. Lookups of a few
/// reads each are so charged as one long lookup of as many reads is.
///
/// The end of a meter checks no bound of its own. The meter checks the bounds at every
/// [`METER_CHECK`] reads of the activation, which is where a run that the charge took past
/// its work bound stops, so a short lookup pays for no check. False once a check of the
/// bounds stopped the meter.
pub(super) fn finish_guard_meter<S: Sink>(meter: Meter, out: &mut S) -> bool {
    debug_assert_eq!(meter.bill, Bill::Guard);
    let stopped = meter.stopped();
    let carry = meter.unbilled.replace(0);
    if carry > 0 {
        let billed = if let Some(cell) = out.guard_reads() {
            let total = cell.get().saturating_add(carry);
            cell.set(total % WORK_READS);
            total / WORK_READS
        } else {
            let prev = out.dl().guard_reads.fetch_add(carry, Ordering::Relaxed);
            (prev.saturating_add(carry) / WORK_READS).saturating_sub(prev / WORK_READS)
        };
        if billed > 0 {
            out.dl().count_guard(billed);
            out.worked(billed);
        }
    }
    !stopped
}

/// Whether the indexed algebraic background carries intrinsic upper bounds or filler/role
/// contradictions (nominal caps, disjoint roles, ranges, or TBox clauses) that can refute a
/// lower-bound-only set of cardinality constraints even without an explicit `≤ m` premise.
#[inline]
fn has_intrinsic_ub(card: &super::dl_card::CardIx) -> bool {
    !card.bg.atom_caps.is_empty()
        || !card.bg.role_disjoint.is_empty()
        || !card.bg.role_ranges.is_empty()
        || !card.bg.atom_clauses.is_empty()
        || !card.bg.atom_disjoint.is_empty()
}

struct ActiveCardState {
    cons: Vec<super::dl_card::CardConstraint>,
    roles: FxHashSet<Role>,
    has_max: bool,
    has_min: bool,
    has_compact_min: bool,
    forced_self: Option<super::dl_card::ForcedSelf>,
    witness_graph: super::dl_card::WitnessGraph,
}

#[allow(clippy::ptr_arg)]
fn card_cons_bytes(cons: &Vec<super::dl_card::CardConstraint>) -> usize {
    cons.capacity()
        .saturating_mul(std::mem::size_of::<super::dl_card::CardConstraint>())
        .saturating_add(cons.iter().map(|c| c.filler.bytes()).sum::<usize>())
}

fn active_card_state_bytes(st: &ActiveCardState) -> usize {
    use super::dl_card::hash_table_bytes;
    let self_b = st.forced_self.as_ref().map_or(0, |fs| {
        fs.roles
            .capacity()
            .saturating_mul(std::mem::size_of::<Role>())
            .saturating_add(fs.filler.bytes())
    });
    let wg_b = st
        .witness_graph
        .witnesses
        .capacity()
        .saturating_mul(std::mem::size_of::<(Role, super::dl_card::FillerExpr)>())
        .saturating_add(
            st.witness_graph
                .witnesses
                .iter()
                .map(|(_, f)| f.bytes())
                .sum::<usize>(),
        )
        .saturating_add(
            st.witness_graph
                .edges
                .capacity()
                .saturating_mul(std::mem::size_of::<(usize, usize)>()),
        );
    card_cons_bytes(&st.cons)
        .saturating_add(hash_table_bytes(
            st.roles.capacity().max(st.roles.len()),
            std::mem::size_of::<Role>(),
        ))
        .saturating_add(self_b)
        .saturating_add(wg_b)
}

#[inline]
fn guard_admit_vec_push<T, S: Sink>(v: &Vec<T>, guard: &mut Guard<'_, S>) -> bool {
    if v.len() < v.capacity() {
        return true;
    }
    let s = std::mem::size_of::<T>();
    let min_cap = if s == 1 {
        8
    } else if s <= 1024 {
        4
    } else {
        1
    };
    let next_cap = v.capacity().saturating_mul(2).max(min_cap);
    let Some(need) = next_cap.checked_mul(s) else {
        return false;
    };
    guard.admit_add(need)
}

#[allow(clippy::too_many_arguments)]
fn holder_constraints(
    card: &super::dl_card::CardIx,
    holder: Ex,
    out: &mut Vec<super::dl_card::CardConstraint>,
    roles: &mut FxHashSet<Role>,
    has_max: &mut bool,
    has_min: &mut bool,
    has_compact_min: &mut bool,
    guard: &mut Guard<'_, impl Sink>,
) -> bool {
    use super::dl_card::{CardConstraint, CardKind, hash_table_bytes};
    if let Some(ids) = card.by_holder.get(&holder) {
        if card.compact_min_holders.contains(&holder) {
            *has_compact_min = true;
        }
        for &id in ids {
            let p = &card.premises[id as usize];
            let vec_grow = if out.len() == out.capacity() {
                out.capacity()
                    .saturating_mul(2)
                    .max(4)
                    .saturating_mul(std::mem::size_of::<CardConstraint>())
            } else {
                0
            };
            let role_grow = if !roles.contains(&p.role) {
                hash_table_bytes(roles.len().saturating_add(1), std::mem::size_of::<Role>())
                    .saturating_sub(hash_table_bytes(roles.len(), std::mem::size_of::<Role>()))
            } else {
                0
            };
            let need = vec_grow
                .saturating_add(role_grow)
                .saturating_add(p.filler.bytes());
            if need > 0 && !guard.admit_add(need) {
                return false;
            }
            if p.kind == CardKind::Max {
                *has_max = true;
            } else {
                *has_min = true;
            }
            roles.insert(p.role);
            out.push(CardConstraint {
                role: p.role,
                filler: p.filler.clone(),
                kind: p.kind,
                n: p.n,
            });
        }
    }
    if let Some((r, forbidden)) = card.universals.get(&holder) {
        let vec_grow = if out.len() == out.capacity() {
            out.capacity()
                .saturating_mul(2)
                .max(4)
                .saturating_mul(std::mem::size_of::<CardConstraint>())
        } else {
            0
        };
        let role_grow = if !roles.contains(r) {
            hash_table_bytes(roles.len().saturating_add(1), std::mem::size_of::<Role>())
                .saturating_sub(hash_table_bytes(roles.len(), std::mem::size_of::<Role>()))
        } else {
            0
        };
        let need = vec_grow
            .saturating_add(role_grow)
            .saturating_add(forbidden.bytes());
        if need > 0 && !guard.admit_add(need) {
            return false;
        }
        *has_max = true;
        roles.insert(*r);
        out.push(CardConstraint {
            role: *r,
            filler: forbidden.clone(),
            kind: CardKind::Max,
            n: 0,
        });
    }
    true
}

fn compute_reachable_roles<S: Sink>(
    card: &super::dl_card::CardIx,
    active_roles: &FxHashSet<Role>,
    guard: &mut Guard<'_, S>,
) -> Option<FxHashSet<Role>> {
    use super::dl_card::hash_table_bytes;
    let est = card.tracked_roles.len().max(active_roles.len());
    let need = hash_table_bytes(est, std::mem::size_of::<Role>());
    if need > 0 && !guard.admit_add(need) {
        return None;
    }
    let mut reachable: FxHashSet<Role> = active_roles.clone();
    // Expand upward (superroles).
    for &r in active_roles {
        if let Some(sups) = card.bg.role_supers.get(&r) {
            reachable.extend(sups.iter().copied());
        }
    }
    // Expand downward (subroles) so subrole upper-bound targets (e.g. `s ⊑ r, ≤n r.⊤ ⊨ ≤n s.⊤`)
    // and subrole conditional holders are always discovered.
    for (&sub_r, sups) in &card.bg.role_supers {
        if sups.iter().any(|s| active_roles.contains(s)) {
            reachable.insert(sub_r);
        }
    }
    Some(reachable)
}

const MAX_WITNESS_EDGES: usize = 4096;

/// Returns whether the graph has to be abstracted. Stop on the first omitted
/// non-loop edge, even if a large Cartesian product remains.
fn witness_product<S: Sink>(
    left: &[usize],
    right: &[usize],
    edges: &mut Vec<(usize, usize)>,
    meter: &Meter,
    guard: &mut Guard<'_, S>,
) -> Option<bool> {
    for &a in left {
        meter.read_mut(1, guard).then_some(())?;
        for &b in right {
            meter.read_mut(1, guard).then_some(())?;
            if a == b {
                continue;
            }
            if edges.len() == MAX_WITNESS_EDGES {
                return Some(true);
            }
            guard_admit_vec_push(edges, guard).then_some(())?;
            edges.push((a.min(b), a.max(b)));
        }
    }
    Some(false)
}

/// Collects all active unit cardinality constraints, Boolean universals, ordinary/rooted
/// existentials (preserving the full pairwise-distinctness `WitnessGraph`), and known
/// self-neighbors from `st`, admitting transient buffers BEFORE allocation through `guard`
/// and releasing temporary staging after dropping it.
fn collect_active_card_state<S: Sink>(
    ix: &Index,
    card: &super::dl_card::CardIx,
    st: &State,
    meter: &Meter,
    guard: &mut Guard<'_, S>,
) -> Option<ActiveCardState> {
    use super::dl_card::{
        CardConstraint, CardKind, FillerExpr, ForcedSelf, WitnessGraph, hash_table_bytes,
    };

    struct SingleWitness {
        role: Role,
        parts: Vec<FillerExpr>,
        filler: FillerExpr,
        tags: Vec<Ex>,
        const_id: Option<u32>,
    }

    let state_mark = guard.bytes();
    let dx = dix(ix);
    let mut active_cons: Vec<CardConstraint> = Vec::new();
    let mut active_roles: FxHashSet<Role> = FxHashSet::default();
    let mut has_max = false;
    let mut has_min = false;
    let mut has_compact_min = false;
    let mut self_roles: Vec<Role> = Vec::new();
    let mut singles: Vec<SingleWitness> = Vec::new();

    for (idx, &e) in st.subs.iter().enumerate() {
        if idx.is_multiple_of(64) && !meter.read_mut(1, guard) {
            drop(singles);
            drop(self_roles);
            drop(active_roles);
            drop(active_cons);
            guard.release_to(state_mark);
            return None;
        }
        if !holder_constraints(
            card,
            e,
            &mut active_cons,
            &mut active_roles,
            &mut has_max,
            &mut has_min,
            &mut has_compact_min,
            guard,
        ) {
            drop(singles);
            drop(self_roles);
            drop(active_roles);
            drop(active_cons);
            guard.release_to(state_mark);
            return None;
        }
        match ix.head(e).node {
            Node::Forall(r, g)
                if !card.universals.contains_key(&e) && card.tracked_roles.contains(&r) =>
            {
                if g == BOTTOM {
                    if !guard_admit_vec_push(&active_cons, guard) {
                        drop(singles);
                        drop(self_roles);
                        drop(active_roles);
                        drop(active_cons);
                        guard.release_to(state_mark);
                        return None;
                    }
                    if !active_roles.contains(&r)
                        && !guard.admit_add(hash_table_bytes(
                            active_roles.len().saturating_add(1),
                            std::mem::size_of::<Role>(),
                        ))
                    {
                        drop(singles);
                        drop(self_roles);
                        drop(active_roles);
                        drop(active_cons);
                        guard.release_to(state_mark);
                        return None;
                    }
                    has_max = true;
                    active_roles.insert(r);
                    active_cons.push(CardConstraint {
                        role: r,
                        filler: FillerExpr::Top,
                        kind: CardKind::Max,
                        n: 0,
                    });
                } else if let Some(&aid) = card.ex_to_atom.get(&g) {
                    let filler_bytes = std::mem::size_of::<FillerExpr>();
                    if !guard_admit_vec_push(&active_cons, guard)
                        || !guard.admit_add(filler_bytes)
                        || (!active_roles.contains(&r)
                            && !guard.admit_add(hash_table_bytes(
                                active_roles.len().saturating_add(1),
                                std::mem::size_of::<Role>(),
                            )))
                    {
                        drop(singles);
                        drop(self_roles);
                        drop(active_roles);
                        drop(active_cons);
                        guard.release_to(state_mark);
                        return None;
                    }
                    let filler = FillerExpr::not(FillerExpr::Atom(aid));
                    has_max = true;
                    active_roles.insert(r);
                    active_cons.push(CardConstraint {
                        role: r,
                        filler,
                        kind: CardKind::Max,
                        n: 0,
                    });
                }
            }
            Node::Exist(r, f) if card.tracked_roles.contains(&r) => {
                // `dx.consts` stores `(const_id, nom_ex)` pairs.
                let nom_cid = dx
                    .consts
                    .iter()
                    .find_map(|&(cid, ex)| (ex == f).then_some(cid));
                let mut parts: Vec<FillerExpr> = Vec::new();
                if f != TOP {
                    if let Some(&aid) = card.ex_to_atom.get(&f) {
                        if !guard_admit_vec_push(&parts, guard) {
                            drop(parts);
                            drop(singles);
                            drop(self_roles);
                            drop(active_roles);
                            drop(active_cons);
                            guard.release_to(state_mark);
                            return None;
                        }
                        parts.push(FillerExpr::Atom(aid));
                    }
                    if let Some(expr) = card.exist_filler.get(&f) {
                        if !guard_admit_vec_push(&parts, guard) || !guard.admit_add(expr.bytes()) {
                            drop(parts);
                            drop(singles);
                            drop(self_roles);
                            drop(active_roles);
                            drop(active_cons);
                            guard.release_to(state_mark);
                            return None;
                        }
                        parts.push(expr.clone());
                    }
                    if let Some(disjs) = card.disjoint_with_atom.get(&f) {
                        for &aid in disjs {
                            if !guard_admit_vec_push(&parts, guard)
                                || !guard.admit_add(std::mem::size_of::<FillerExpr>())
                            {
                                drop(parts);
                                drop(singles);
                                drop(self_roles);
                                drop(active_roles);
                                drop(active_cons);
                                guard.release_to(state_mark);
                                return None;
                            }
                            parts.push(FillerExpr::not(FillerExpr::Atom(aid)));
                        }
                    }
                }
                let mut tags: Vec<Ex> = Vec::new();
                if f != TOP && f != BOTTOM {
                    if !guard_admit_vec_push(&tags, guard) {
                        drop(parts);
                        drop(singles);
                        drop(self_roles);
                        drop(active_roles);
                        drop(active_cons);
                        guard.release_to(state_mark);
                        return None;
                    }
                    tags.push(f);
                }
                if let Some(cid) = nom_cid
                    && let Some(existing) = singles
                        .iter_mut()
                        .find(|sw| sw.role == r && sw.const_id == Some(cid))
                {
                    for p in parts {
                        if !guard_admit_vec_push(&existing.parts, guard) {
                            drop(tags);
                            drop(singles);
                            drop(self_roles);
                            drop(active_roles);
                            drop(active_cons);
                            guard.release_to(state_mark);
                            return None;
                        }
                        existing.parts.push(p);
                    }
                    for t in tags {
                        if !existing.tags.contains(&t) {
                            if !guard_admit_vec_push(&existing.tags, guard) {
                                drop(singles);
                                drop(self_roles);
                                drop(active_roles);
                                drop(active_cons);
                                guard.release_to(state_mark);
                                return None;
                            }
                            existing.tags.push(t);
                        }
                    }
                    continue;
                }
                if !guard_admit_vec_push(&singles, guard) {
                    drop(tags);
                    drop(parts);
                    drop(singles);
                    drop(self_roles);
                    drop(active_roles);
                    drop(active_cons);
                    guard.release_to(state_mark);
                    return None;
                }
                singles.push(SingleWitness {
                    role: r,
                    parts,
                    filler: FillerExpr::Top,
                    tags,
                    const_id: nom_cid,
                });
            }
            Node::SelfLoop(r) => {
                if card.tracked_roles.contains(&r) {
                    if !guard_admit_vec_push(&self_roles, guard) {
                        drop(singles);
                        drop(self_roles);
                        drop(active_roles);
                        drop(active_cons);
                        guard.release_to(state_mark);
                        return None;
                    }
                    self_roles.push(r);
                }
                if let Some(inv_r) = ix.roles.inv(r)
                    && card.tracked_roles.contains(&inv_r)
                {
                    if !guard_admit_vec_push(&self_roles, guard) {
                        drop(singles);
                        drop(self_roles);
                        drop(active_roles);
                        drop(active_cons);
                        guard.release_to(state_mark);
                        return None;
                    }
                    self_roles.push(inv_r);
                }
            }
            _ => {}
        }
    }

    // Collect rooted local role edges `r(x, c)` and unit constant inequalities `c1 != c2`
    // from the context's clause store.
    let mut unit_ne: FxHashSet<(u32, u32)> = FxHashSet::default();
    if dx.root.is_some()
        && let Some(d) = dl(st)
        && !d.store.by_xl.is_empty()
        && let Some(ts) = d.store.terms.as_deref()
    {
        use super::dl_clause::{RTerm, XLit};
        let inv = |s| dx.inv(ix, s);
        let mut seen_edges: FxHashSet<(Role, u32)> = FxHashSet::default();
        if let Some(x_clauses) = ts.any.get(&RTerm::X) {
            for &ci in x_clauses {
                if !meter.read_mut(1, guard) {
                    drop(seen_edges);
                    drop(unit_ne);
                    drop(singles);
                    drop(self_roles);
                    drop(active_roles);
                    drop(active_cons);
                    guard.release_to(state_mark);
                    return None;
                }
                let s = &d.store.clauses[ci as usize];
                if d.store.is_dead(ci as usize) || !s.c.body().is_empty() || s.c.head().len() != 1 {
                    continue;
                }
                let lit = s.c.head()[0];
                if lit.kind() != XL {
                    continue;
                }
                let view = guard.dl().lits.view(lit, inv);
                let Some((role, RTerm::C(const_id))) = super::dl_root::count::local_edge(view, inv)
                else {
                    continue;
                };
                if !card.tracked_roles.contains(&role) || seen_edges.contains(&(role, const_id)) {
                    continue;
                }
                let se_need = hash_table_bytes(
                    seen_edges.len().saturating_add(1),
                    std::mem::size_of::<(Role, u32)>(),
                );
                if !guard.admit_add(se_need) {
                    drop(seen_edges);
                    drop(unit_ne);
                    drop(singles);
                    drop(self_roles);
                    drop(active_roles);
                    drop(active_cons);
                    guard.release_to(state_mark);
                    return None;
                }
                seen_edges.insert((role, const_id));

                // Reuse an existing `(role, Some(const_id))` witness from `st.subs` instead of
                // duplicating the same rooted successor.
                if singles
                    .iter()
                    .any(|sw| sw.role == role && sw.const_id == Some(const_id))
                {
                    continue;
                }
                if !guard_admit_vec_push(&singles, guard) {
                    drop(seen_edges);
                    drop(unit_ne);
                    drop(singles);
                    drop(self_roles);
                    drop(active_roles);
                    drop(active_cons);
                    guard.release_to(state_mark);
                    return None;
                }
                singles.push(SingleWitness {
                    role,
                    parts: Vec::new(),
                    filler: FillerExpr::Top,
                    tags: Vec::new(),
                    const_id: Some(const_id),
                });
            }
        }
        drop(seen_edges);

        // For every unique rooted constant present among `singles`, enrich all matching
        // witnesses with nominal facts, `XLit::Atom(_, C(cid))` facts, and unit `XLit::Ne`
        // inequalities (scanning each constant at most once).
        let mut scanned_consts: FxHashSet<u32> = FxHashSet::default();
        for wi in 0..singles.len() {
            let Some(const_id) = singles[wi].const_id else {
                continue;
            };
            if scanned_consts.contains(&const_id) {
                continue;
            }
            let sc_need = hash_table_bytes(
                scanned_consts.len().saturating_add(1),
                std::mem::size_of::<u32>(),
            );
            if !guard.admit_add(sc_need) {
                drop(scanned_consts);
                drop(unit_ne);
                drop(singles);
                drop(self_roles);
                drop(active_roles);
                drop(active_cons);
                guard.release_to(state_mark);
                return None;
            }
            scanned_consts.insert(const_id);

            let mut c_parts: Vec<FillerExpr> = Vec::new();
            let mut c_tags: Vec<Ex> = Vec::new();
            // `dx.consts` stores `(const_id, nom_ex)` pairs.
            if let Some(nom_ex) = dx
                .consts
                .iter()
                .find_map(|&(cid, ex)| (cid == const_id).then_some(ex))
            {
                if !guard_admit_vec_push(&c_tags, guard) {
                    drop(c_tags);
                    drop(c_parts);
                    drop(scanned_consts);
                    drop(unit_ne);
                    drop(singles);
                    drop(self_roles);
                    drop(active_roles);
                    drop(active_cons);
                    guard.release_to(state_mark);
                    return None;
                }
                c_tags.push(nom_ex);
                if let Some(&aid) = card.ex_to_atom.get(&nom_ex) {
                    if !guard_admit_vec_push(&c_parts, guard) {
                        drop(c_tags);
                        drop(c_parts);
                        drop(scanned_consts);
                        drop(unit_ne);
                        drop(singles);
                        drop(self_roles);
                        drop(active_roles);
                        drop(active_cons);
                        guard.release_to(state_mark);
                        return None;
                    }
                    c_parts.push(FillerExpr::Atom(aid));
                }
                if let Some(expr) = card.exist_filler.get(&nom_ex) {
                    if !guard_admit_vec_push(&c_parts, guard) || !guard.admit_add(expr.bytes()) {
                        drop(c_tags);
                        drop(c_parts);
                        drop(scanned_consts);
                        drop(unit_ne);
                        drop(singles);
                        drop(self_roles);
                        drop(active_roles);
                        drop(active_cons);
                        guard.release_to(state_mark);
                        return None;
                    }
                    c_parts.push(expr.clone());
                }
                if let Some(disjs) = card.disjoint_with_atom.get(&nom_ex) {
                    for &aid in disjs {
                        if !guard_admit_vec_push(&c_parts, guard)
                            || !guard.admit_add(std::mem::size_of::<FillerExpr>())
                        {
                            drop(c_tags);
                            drop(c_parts);
                            drop(scanned_consts);
                            drop(unit_ne);
                            drop(singles);
                            drop(self_roles);
                            drop(active_roles);
                            drop(active_cons);
                            guard.release_to(state_mark);
                            return None;
                        }
                        c_parts.push(FillerExpr::not(FillerExpr::Atom(aid)));
                    }
                }
            }
            if let Some(c_clauses) = ts.any.get(&RTerm::C(const_id)) {
                for (cidx, &cci) in c_clauses.iter().enumerate() {
                    if cidx.is_multiple_of(32) && !meter.read_mut(1, guard) {
                        drop(c_tags);
                        drop(c_parts);
                        drop(scanned_consts);
                        drop(unit_ne);
                        drop(singles);
                        drop(self_roles);
                        drop(active_roles);
                        drop(active_cons);
                        guard.release_to(state_mark);
                        return None;
                    }
                    let cs = &d.store.clauses[cci as usize];
                    if d.store.is_dead(cci as usize)
                        || !cs.c.body().is_empty()
                        || cs.c.head().len() != 1
                    {
                        continue;
                    }
                    let cl = cs.c.head()[0];
                    if cl.kind() == XL {
                        match guard.dl().lits.view(cl, inv) {
                            XLit::Atom(atom_ex, RTerm::C(cid2)) if cid2 == const_id => {
                                if !c_tags.contains(&atom_ex) {
                                    if !guard_admit_vec_push(&c_tags, guard) {
                                        drop(c_tags);
                                        drop(c_parts);
                                        drop(scanned_consts);
                                        drop(unit_ne);
                                        drop(singles);
                                        drop(self_roles);
                                        drop(active_roles);
                                        drop(active_cons);
                                        guard.release_to(state_mark);
                                        return None;
                                    }
                                    c_tags.push(atom_ex);
                                }
                                if let Some(&aid) = card.ex_to_atom.get(&atom_ex) {
                                    if !guard_admit_vec_push(&c_parts, guard) {
                                        drop(c_tags);
                                        drop(c_parts);
                                        drop(scanned_consts);
                                        drop(unit_ne);
                                        drop(singles);
                                        drop(self_roles);
                                        drop(active_roles);
                                        drop(active_cons);
                                        guard.release_to(state_mark);
                                        return None;
                                    }
                                    c_parts.push(FillerExpr::Atom(aid));
                                }
                                if let Some(disjs) = card.disjoint_with_atom.get(&atom_ex) {
                                    for &aid in disjs {
                                        if !guard_admit_vec_push(&c_parts, guard)
                                            || !guard.admit_add(std::mem::size_of::<FillerExpr>())
                                        {
                                            drop(c_tags);
                                            drop(c_parts);
                                            drop(scanned_consts);
                                            drop(unit_ne);
                                            drop(singles);
                                            drop(self_roles);
                                            drop(active_roles);
                                            drop(active_cons);
                                            guard.release_to(state_mark);
                                            return None;
                                        }
                                        c_parts.push(FillerExpr::not(FillerExpr::Atom(aid)));
                                    }
                                }
                            }
                            XLit::Ne(RTerm::C(c1), RTerm::C(c2)) if c1 != c2 => {
                                let pair = (c1.min(c2), c1.max(c2));
                                if !unit_ne.contains(&pair) {
                                    let ne_need = hash_table_bytes(
                                        unit_ne.len().saturating_add(1),
                                        std::mem::size_of::<(u32, u32)>(),
                                    );
                                    if !guard.admit_add(ne_need) {
                                        drop(c_tags);
                                        drop(c_parts);
                                        drop(scanned_consts);
                                        drop(unit_ne);
                                        drop(singles);
                                        drop(self_roles);
                                        drop(active_roles);
                                        drop(active_cons);
                                        guard.release_to(state_mark);
                                        return None;
                                    }
                                    unit_ne.insert(pair);
                                }
                            }
                            _ => {}
                        }
                    }
                }
            }
            for sw in &mut singles {
                if sw.const_id == Some(const_id) {
                    for p in &c_parts {
                        if !guard_admit_vec_push(&sw.parts, guard) || !guard.admit_add(p.bytes()) {
                            drop(c_tags);
                            drop(c_parts);
                            drop(scanned_consts);
                            drop(unit_ne);
                            drop(singles);
                            drop(self_roles);
                            drop(active_roles);
                            drop(active_cons);
                            guard.release_to(state_mark);
                            return None;
                        }
                        sw.parts.push(p.clone());
                    }
                    for &t in &c_tags {
                        if !sw.tags.contains(&t) {
                            if !guard_admit_vec_push(&sw.tags, guard) {
                                drop(c_tags);
                                drop(c_parts);
                                drop(scanned_consts);
                                drop(unit_ne);
                                drop(singles);
                                drop(self_roles);
                                drop(active_roles);
                                drop(active_cons);
                                guard.release_to(state_mark);
                                return None;
                            }
                            sw.tags.push(t);
                        }
                    }
                }
            }
            drop(c_tags);
            drop(c_parts);
        }
        drop(scanned_consts);
    }

    // Finalize normalized fillers and deduped tags for every single witness.
    for sw in &mut singles {
        sw.tags.sort_unstable();
        sw.tags.dedup();
        let flat_est = sw
            .parts
            .len()
            .saturating_mul(std::mem::size_of::<FillerExpr>())
            .saturating_mul(2);
        if flat_est > 0 && !guard.admit_add(flat_est) {
            drop(unit_ne);
            drop(singles);
            drop(self_roles);
            drop(active_roles);
            drop(active_cons);
            guard.release_to(state_mark);
            return None;
        }
        let parts = std::mem::take(&mut sw.parts);
        sw.filler = FillerExpr::and(parts);
    }

    // Aggregate ordinary & rooted single-successor witnesses:
    // 1. Emit fast O(m) single-bucket lower bounds (covering pure unfolded witness cliques
    //    such as `w_1..w_50` without expanding `O(m^2)` edges).
    // 2. Build the full pairwise-distinctness `WitnessGraph` over all witnesses carrying
    //    `unit_ne` edges, cross-bucket disjointness, or multi-set disjointness (with no `<= 32`
    //    truncation cap; if an extreme edge count exceeds `MAX_WITNESS_EDGES`, mark `abstracted`).
    let mut witness_graph = WitnessGraph::default();
    if !singles.is_empty() {
        let mut buckets: Vec<(Role, FillerExpr, Vec<usize>)> = Vec::new();
        let mut witness_bucket: Vec<usize> = Vec::new();
        if !guard.admit_add(singles.len().saturating_mul(std::mem::size_of::<usize>())) {
            drop(unit_ne);
            drop(singles);
            drop(self_roles);
            drop(active_roles);
            drop(active_cons);
            guard.release_to(state_mark);
            return None;
        }
        witness_bucket.reserve_exact(singles.len());
        // The members of disjoint sets at or above the tags of each witness, each once
        // for a witness, and the witnesses of each member in ascending order. The
        // passes below read the disjoint sets by member, so a member of many sets under
        // many tags is read once and not once for each tag.
        let fail = |guard: &mut Guard<'_, S>| -> Option<ActiveCardState> {
            guard.release_to(state_mark);
            None
        };
        let mut w_members: Vec<u32> = Vec::new();
        let mut w_span: Vec<(usize, usize)> = Vec::new();
        let mut hits: FxHashMap<u32, Vec<usize>> = FxHashMap::default();
        if !guard.admit_add(
            singles
                .len()
                .saturating_mul(std::mem::size_of::<(usize, usize)>()),
        ) {
            return fail(guard);
        }
        w_span.reserve_exact(singles.len());
        for (wi, sw) in singles.iter().enumerate() {
            if !meter.read_mut(1, guard) {
                return fail(guard);
            }
            let from = w_members.len();
            for &t in &sw.tags {
                if !meter.read_mut(1, guard) {
                    return fail(guard);
                }
                for &m in card.filler_disj_tags.members_above(t) {
                    if !meter.read_mut(1, guard) {
                        return fail(guard);
                    }
                    if !hits.contains_key(&m) && hits.len() == hits.capacity() {
                        let grown = hits.capacity().saturating_mul(2).max(4);
                        if !guard.admit_add(hash_table_bytes(
                            grown,
                            std::mem::size_of::<(u32, Vec<usize>)>(),
                        )) {
                            return fail(guard);
                        }
                        hits.reserve(grown - hits.len());
                    }
                    let list = hits.entry(m).or_default();
                    if list.last() == Some(&wi) {
                        continue;
                    }
                    if !guard_admit_vec_push(list, guard) {
                        return fail(guard);
                    }
                    list.push(wi);
                    if !guard_admit_vec_push(&w_members, guard) {
                        return fail(guard);
                    }
                    w_members.push(m);
                }
            }
            w_span.push((from, w_members.len()));
        }
        // the members above the witnesses of the bucket in hand, and the bucket that
        // marked each member last
        let mut bucket_members: Vec<u32> = Vec::new();
        let mut bucket_of: FxHashMap<u32, usize> = FxHashMap::default();
        if !hits.is_empty() {
            if !guard.admit_add(hash_table_bytes(
                hits.len(),
                std::mem::size_of::<(u32, usize)>(),
            )) {
                return fail(guard);
            }
            bucket_of.reserve(hits.len());
        }
        for (idx, sw) in singles.iter().enumerate() {
            if let Some((bi, (_, _, idxs))) = buckets
                .iter_mut()
                .enumerate()
                .find(|(_, (r, f, _))| *r == sw.role && *f == sw.filler)
            {
                if !guard_admit_vec_push(idxs, guard) {
                    return fail(guard);
                }
                idxs.push(idx);
                witness_bucket.push(bi);
            } else {
                let bi = buckets.len();
                if !guard_admit_vec_push(&buckets, guard)
                    || !guard.admit_add(
                        sw.filler
                            .bytes()
                            .saturating_add(std::mem::size_of::<usize>()),
                    )
                {
                    return fail(guard);
                }
                buckets.push((sw.role, sw.filler.clone(), vec![idx]));
                witness_bucket.push(bi);
            }
        }

        // Emit fast single-bucket lower bounds from single-disjoint-set cliques (or 1).
        for (bi, (role, filler, idxs)) in buckets.iter().enumerate() {
            if bi > 0 && bi.is_multiple_of(32) && !meter.read_mut(1, guard) {
                return fail(guard);
            }
            let mut q = 1u64;
            if idxs.len() >= 2 {
                // the sets of more than two slots, by the slots that the bucket fills
                let mut by_set: FxHashMap<u32, FxHashSet<u32>> = FxHashMap::default();
                bucket_members.clear();
                for &si in idxs {
                    let (from, to) = w_span[si];
                    for &m in &w_members[from..to] {
                        if !meter.read_mut(1, guard) {
                            return fail(guard);
                        }
                        if bucket_of.insert(m, bi) != Some(bi) {
                            if !guard_admit_vec_push(&bucket_members, guard) {
                                return fail(guard);
                            }
                            bucket_members.push(m);
                        }
                        for &(sid, slot) in card.filler_disj_tags.wide(m) {
                            if !meter.read_mut(1, guard) {
                                return fail(guard);
                            }
                            let s_need = hash_table_bytes(
                                by_set.len().saturating_add(1),
                                std::mem::size_of::<(u32, FxHashSet<u32>)>(),
                            );
                            if !by_set.contains_key(&sid) && !guard.admit_add(s_need) {
                                return fail(guard);
                            }
                            let entry = by_set.entry(sid).or_default();
                            if !entry.contains(&slot) {
                                let sl_need = hash_table_bytes(
                                    entry.len().saturating_add(1),
                                    std::mem::size_of::<u32>(),
                                );
                                if !guard.admit_add(sl_need) {
                                    return fail(guard);
                                }
                                entry.insert(slot);
                            }
                        }
                    }
                }
                for slots in by_set.values() {
                    q = q.max(slots.len() as u64);
                }
                drop(by_set);
                // A set of two slots fills both when its two members are above
                // witnesses of the bucket. Each member reads the shorter of its
                // partners and the members of the bucket.
                'narrow: for &m in &bucket_members {
                    if q >= 2 {
                        break;
                    }
                    let partners = card.filler_disj_tags.partners(m);
                    if partners.len() <= bucket_members.len() {
                        for p in partners {
                            if !meter.read_mut(1, guard) {
                                return fail(guard);
                            }
                            if bucket_of.get(p) == Some(&bi) {
                                q = 2;
                                break 'narrow;
                            }
                        }
                    } else {
                        for b in &bucket_members {
                            if !meter.read_mut(1, guard) {
                                return fail(guard);
                            }
                            if partners.binary_search(b).is_ok() {
                                q = 2;
                                break 'narrow;
                            }
                        }
                    }
                }
            }
            let already_stronger = active_cons.iter().any(|c| {
                c.role == *role && c.kind == CardKind::Min && c.n >= q && c.filler == *filler
            });
            if !already_stronger {
                if !guard_admit_vec_push(&active_cons, guard)
                    || !guard.admit_add(filler.bytes())
                    || (!active_roles.contains(role)
                        && !guard.admit_add(hash_table_bytes(
                            active_roles.len().saturating_add(1),
                            std::mem::size_of::<Role>(),
                        )))
                {
                    return fail(guard);
                }
                has_min = true;
                active_roles.insert(*role);
                active_cons.push(CardConstraint {
                    role: *role,
                    filler: filler.clone(),
                    kind: CardKind::Min,
                    n: q,
                });
            }
        }
        drop(buckets);

        // Build full witness inequality graph edges `(i, j)` (`i < j`).
        let mut raw_edges = Vec::new();
        let abstracted = 'edges: {
            // (a) Explicit `unit_ne` constant inequalities (all witnesses, no `<= 32` cap).
            let mut in_unit_ne: Vec<bool> = Vec::new();
            if !guard.admit_add(singles.len().saturating_mul(std::mem::size_of::<bool>())) {
                return fail(guard);
            }
            in_unit_ne.resize(singles.len(), false);
            if !unit_ne.is_empty() {
                let mut const_to_w: FxHashMap<u32, Vec<usize>> = FxHashMap::default();
                for (wi, sw) in singles.iter().enumerate() {
                    if !meter.read_mut(1, guard) {
                        return fail(guard);
                    }
                    if let Some(cid) = sw.const_id {
                        if !const_to_w.contains_key(&cid)
                            && !guard.admit_add(hash_table_bytes(
                                const_to_w.len().saturating_add(1),
                                std::mem::size_of::<(u32, Vec<usize>)>(),
                            ))
                        {
                            return fail(guard);
                        }
                        let entry = const_to_w.entry(cid).or_default();
                        if !guard_admit_vec_push(entry, guard) {
                            return fail(guard);
                        }
                        entry.push(wi);
                    }
                }
                for &(c1, c2) in &unit_ne {
                    if !meter.read_mut(1, guard) {
                        return fail(guard);
                    }
                    if let (Some(ws1), Some(ws2)) = (const_to_w.get(&c1), const_to_w.get(&c2)) {
                        for &i in ws1.iter().chain(ws2) {
                            if !meter.read_mut(1, guard) {
                                return fail(guard);
                            }
                            in_unit_ne[i] = true;
                        }
                        match witness_product(ws1, ws2, &mut raw_edges, meter, guard) {
                            None => return fail(guard),
                            Some(true) => break 'edges true,
                            Some(false) => {}
                        }
                    }
                }
                drop(const_to_w);
            }

            // (b) Disjoint-set edges (`filler_disj_tags`): skip only pure single-bucket,
            // single-set cliques that touch no `unit_ne` edges (already exact in `active_cons`).
            let mut sid_members: FxHashMap<u32, Vec<(u32, usize)>> = FxHashMap::default();
            let mut witness_sid_count: Vec<u32> = Vec::new();
            if !guard.admit_add(singles.len().saturating_mul(std::mem::size_of::<u32>())) {
                return fail(guard);
            }
            witness_sid_count.resize(singles.len(), 0);
            for wi in 0..singles.len() {
                let (from, to) = w_span[wi];
                for &m in &w_members[from..to] {
                    if !meter.read_mut(1, guard) {
                        return fail(guard);
                    }
                    for &(sid, slot) in card.filler_disj_tags.wide(m) {
                        if !meter.read_mut(1, guard) {
                            return fail(guard);
                        }
                        if !sid_members.contains_key(&sid)
                            && !guard.admit_add(hash_table_bytes(
                                sid_members.len().saturating_add(1),
                                std::mem::size_of::<(u32, Vec<(u32, usize)>)>(),
                            ))
                        {
                            return fail(guard);
                        }
                        let entry = sid_members.entry(sid).or_default();
                        if !guard_admit_vec_push(entry, guard) {
                            return fail(guard);
                        }
                        entry.push((slot, wi));
                    }
                }
                let Some(n) = card
                    .filler_disj_tags
                    .sets_up_to_two_polled(&w_members[from..to], || meter.read_mut(1, guard))
                else {
                    return fail(guard);
                };
                witness_sid_count[wi] = n;
            }
            for members in sid_members.values() {
                if !meter.read_mut(1, guard) {
                    return fail(guard);
                }
                if members.len() < 2 {
                    continue;
                }
                let first_b = witness_bucket[members[0].1];
                let mut pure_single_bucket = true;
                for wi in members.iter().map(|&(_, wi)| wi) {
                    if !meter.read_mut(1, guard) {
                        return fail(guard);
                    }
                    if witness_bucket[wi] != first_b || in_unit_ne[wi] || witness_sid_count[wi] > 1
                    {
                        pure_single_bucket = false;
                        break;
                    }
                }
                if pure_single_bucket {
                    continue;
                }
                for i in 0..members.len() {
                    if !meter.read_mut(1, guard) {
                        return fail(guard);
                    }
                    let (sa, wa) = members[i];
                    for &(sb, wb) in &members[(i + 1)..] {
                        if !meter.read_mut(1, guard) {
                            return fail(guard);
                        }
                        if sa != sb && wa != wb {
                            if raw_edges.len() == MAX_WITNESS_EDGES {
                                break 'edges true;
                            }
                            if !guard_admit_vec_push(&raw_edges, guard) {
                                return fail(guard);
                            }
                            raw_edges.push((wa.min(wb), wa.max(wb)));
                        }
                    }
                }
            }
            // The sets of two slots, read as the pairs of their members: every witness of
            // one member is apart from every witness of the other. A member reads the
            // shorter of its partners and the members above some witness, and a pair is
            // taken at its lesser member.
            for &e in &w_members {
                if !meter.read_mut(1, guard) {
                    return fail(guard);
                }
                // each member once, at its first witness
                if bucket_of.insert(e, usize::MAX) == Some(usize::MAX) {
                    continue;
                }
                let partners = card.filler_disj_tags.partners(e);
                let by_partner = partners.len() <= hits.len();
                let mut at = 0usize;
                let mut others = hits.keys();
                loop {
                    if !meter.read_mut(1, guard) {
                        return fail(guard);
                    }
                    let p = if by_partner {
                        let Some(&p) = partners.get(at) else {
                            break;
                        };
                        at += 1;
                        if !hits.contains_key(&p) {
                            continue;
                        }
                        p
                    } else {
                        let Some(&p) = others.next() else {
                            break;
                        };
                        if partners.binary_search(&p).is_err() {
                            continue;
                        }
                        p
                    };
                    if p < e {
                        continue;
                    }
                    let (we, wp) = (&hits[&e], &hits[&p]);
                    let first_b = witness_bucket[we[0]];
                    let mut pure_single_bucket = true;
                    for wi in we.iter().chain(wp).copied() {
                        if !meter.read_mut(1, guard) {
                            return fail(guard);
                        }
                        if witness_bucket[wi] != first_b
                            || in_unit_ne[wi]
                            || witness_sid_count[wi] > 1
                        {
                            pure_single_bucket = false;
                            break;
                        }
                    }
                    if pure_single_bucket {
                        continue;
                    }
                    match witness_product(we, wp, &mut raw_edges, meter, guard) {
                        None => return fail(guard),
                        Some(true) => break 'edges true,
                        Some(false) => {}
                    }
                }
            }
            drop(bucket_of);
            drop(bucket_members);
            drop(hits);
            drop(w_span);
            drop(w_members);
            drop(sid_members);
            drop(witness_sid_count);
            drop(in_unit_ne);
            drop(witness_bucket);

            // (c) Tracked-atom disjointness (`ex_to_atom` vs `disjoint_with_atom`) across witnesses.
            let mut atom_to_w: FxHashMap<u32, Vec<usize>> = FxHashMap::default();
            for (wi, sw) in singles.iter().enumerate() {
                if !meter.read_mut(1, guard) {
                    return fail(guard);
                }
                for &t in &sw.tags {
                    if !meter.read_mut(1, guard) {
                        return fail(guard);
                    }
                    if let Some(&aid) = card.ex_to_atom.get(&t) {
                        if !atom_to_w.contains_key(&aid)
                            && !guard.admit_add(hash_table_bytes(
                                atom_to_w.len().saturating_add(1),
                                std::mem::size_of::<(u32, Vec<usize>)>(),
                            ))
                        {
                            return fail(guard);
                        }
                        let entry = atom_to_w.entry(aid).or_default();
                        if entry.last() != Some(&wi) {
                            if !guard_admit_vec_push(entry, guard) {
                                return fail(guard);
                            }
                            entry.push(wi);
                        }
                    }
                }
            }
            if !atom_to_w.is_empty() {
                for (wi, sw) in singles.iter().enumerate() {
                    if !meter.read_mut(1, guard) {
                        return fail(guard);
                    }
                    for &t in &sw.tags {
                        if !meter.read_mut(1, guard) {
                            return fail(guard);
                        }
                        if let Some(disjs) = card.disjoint_with_atom.get(&t) {
                            for &aid in disjs {
                                if !meter.read_mut(1, guard) {
                                    return fail(guard);
                                }
                                if let Some(others) = atom_to_w.get(&aid) {
                                    match witness_product(
                                        &[wi],
                                        others,
                                        &mut raw_edges,
                                        meter,
                                        guard,
                                    ) {
                                        None => return fail(guard),
                                        Some(true) => break 'edges true,
                                        Some(false) => {}
                                    }
                                }
                            }
                        }
                    }
                }
            }
            false
        };

        if sort_polled(&mut raw_edges, &mut |n| {
            meter.read_mut(n, guard).then_some(()).ok_or(())
        })
        .is_err()
        {
            return fail(guard);
        }
        let mut unique = 0;
        for i in 0..raw_edges.len() {
            if !meter.read_mut(1, guard) {
                return fail(guard);
            }
            if unique == 0 || raw_edges[unique - 1] != raw_edges[i] {
                raw_edges[unique] = raw_edges[i];
                unique += 1;
            }
        }
        raw_edges.truncate(unique);
        if !raw_edges.is_empty() || abstracted {
            let mut remap: Vec<usize> = Vec::new();
            if !guard.admit_add(singles.len().saturating_mul(std::mem::size_of::<usize>())) {
                drop(raw_edges);
                drop(unit_ne);
                drop(singles);
                drop(self_roles);
                drop(active_roles);
                drop(active_cons);
                guard.release_to(state_mark);
                return None;
            }
            remap.resize(singles.len(), usize::MAX);
            for &(u, v) in &raw_edges {
                if !meter.read_mut(1, guard) {
                    return fail(guard);
                }
                for x in [u, v] {
                    if remap[x] == usize::MAX {
                        let ni = witness_graph.witnesses.len();
                        remap[x] = ni;
                        let r = singles[x].role;
                        let f_bytes = singles[x].filler.bytes();
                        if !guard_admit_vec_push(&witness_graph.witnesses, guard)
                            || !guard.admit_add(f_bytes)
                            || (!active_roles.contains(&r)
                                && !guard.admit_add(hash_table_bytes(
                                    active_roles.len().saturating_add(1),
                                    std::mem::size_of::<Role>(),
                                )))
                        {
                            drop(remap);
                            drop(raw_edges);
                            drop(witness_graph);
                            drop(unit_ne);
                            drop(singles);
                            drop(self_roles);
                            drop(active_roles);
                            drop(active_cons);
                            guard.release_to(state_mark);
                            return None;
                        }
                        active_roles.insert(r);
                        has_min = true;
                        witness_graph.witnesses.push((r, singles[x].filler.clone()));
                    }
                }
            }
            let e_bytes = raw_edges
                .len()
                .saturating_mul(std::mem::size_of::<(usize, usize)>());
            if e_bytes > 0 && !guard.admit_add(e_bytes) {
                drop(remap);
                drop(raw_edges);
                drop(witness_graph);
                drop(unit_ne);
                drop(singles);
                drop(self_roles);
                drop(active_roles);
                drop(active_cons);
                guard.release_to(state_mark);
                return None;
            }
            let mut compact_edges = Vec::with_capacity(raw_edges.len());
            for (u, v) in raw_edges {
                if !meter.read_mut(1, guard) {
                    return fail(guard);
                }
                let lu = remap[u];
                let lv = remap[v];
                compact_edges.push((lu.min(lv), lu.max(lv)));
            }
            // The remapping is injective, so the edges remain distinct.
            if sort_polled(&mut compact_edges, &mut |n| {
                meter.read_mut(n, guard).then_some(()).ok_or(())
            })
            .is_err()
            {
                return fail(guard);
            }
            witness_graph.edges = compact_edges;
            witness_graph.abstracted = abstracted;
            drop(remap);
        } else {
            drop(raw_edges);
        }
    }
    drop(singles);
    drop(unit_ne);

    // Build forced self-neighbor constraint if any tracked `Node::SelfLoop` holds at `x`.
    let forced_self = if !self_roles.is_empty() {
        self_roles.sort_unstable();
        self_roles.dedup();
        let mut parts: Vec<FillerExpr> = Vec::new();
        for &e in &st.subs {
            if let Some(&aid) = card.ex_to_atom.get(&e) {
                if !guard_admit_vec_push(&parts, guard) {
                    drop(parts);
                    drop(witness_graph);
                    drop(self_roles);
                    drop(active_roles);
                    drop(active_cons);
                    guard.release_to(state_mark);
                    return None;
                }
                parts.push(FillerExpr::Atom(aid));
            }
            if let Some(disjs) = card.disjoint_with_atom.get(&e) {
                for &aid in disjs {
                    if !guard_admit_vec_push(&parts, guard)
                        || !guard.admit_add(std::mem::size_of::<FillerExpr>())
                    {
                        drop(parts);
                        drop(witness_graph);
                        drop(self_roles);
                        drop(active_roles);
                        drop(active_cons);
                        guard.release_to(state_mark);
                        return None;
                    }
                    parts.push(FillerExpr::not(FillerExpr::Atom(aid)));
                }
            }
        }
        // Also include body-free tracked-atom disjunctions holding at `x`.
        if let Some(d) = dl(st) {
            for (ci, s) in d.store.clauses.iter().enumerate() {
                if ci > 0 && ci.is_multiple_of(64) && !meter.read_mut(1, guard) {
                    drop(parts);
                    drop(witness_graph);
                    drop(self_roles);
                    drop(active_roles);
                    drop(active_cons);
                    guard.release_to(state_mark);
                    return None;
                }
                if d.store.is_dead(ci) || !s.c.body().is_empty() || s.c.head().len() < 2 {
                    continue;
                }
                let mut all_tracked = true;
                for &l in s.c.head() {
                    if !(l.kind() == X && card.ex_to_atom.contains_key(&l.atom())) {
                        all_tracked = false;
                        break;
                    }
                }
                if all_tracked {
                    let disj_bytes =
                        s.c.head()
                            .len()
                            .saturating_mul(std::mem::size_of::<FillerExpr>())
                            .saturating_mul(2);
                    if !guard_admit_vec_push(&parts, guard) || !guard.admit_add(disj_bytes) {
                        drop(parts);
                        drop(witness_graph);
                        drop(self_roles);
                        drop(active_roles);
                        drop(active_cons);
                        guard.release_to(state_mark);
                        return None;
                    }
                    let disj: Vec<FillerExpr> =
                        s.c.head()
                            .iter()
                            .map(|l| FillerExpr::Atom(card.ex_to_atom[&l.atom()]))
                            .collect();
                    if !disj.is_empty() {
                        parts.push(FillerExpr::or(disj));
                    }
                }
            }
        }
        let flat_est = parts
            .len()
            .saturating_mul(std::mem::size_of::<FillerExpr>())
            .saturating_mul(2);
        if flat_est > 0 && !guard.admit_add(flat_est) {
            drop(parts);
            drop(witness_graph);
            drop(self_roles);
            drop(active_roles);
            drop(active_cons);
            guard.release_to(state_mark);
            return None;
        }
        let filler = FillerExpr::and(parts);
        for &r in &self_roles {
            if !active_roles.contains(&r)
                && !guard.admit_add(hash_table_bytes(
                    active_roles.len().saturating_add(1),
                    std::mem::size_of::<Role>(),
                ))
            {
                drop(filler);
                drop(witness_graph);
                drop(self_roles);
                drop(active_roles);
                drop(active_cons);
                guard.release_to(state_mark);
                return None;
            }
            active_roles.insert(r);
        }
        has_min = true;
        Some(ForcedSelf {
            roles: self_roles,
            filler,
        })
    } else {
        drop(self_roles);
        None
    };

    let state = ActiveCardState {
        cons: active_cons,
        roles: active_roles,
        has_max,
        has_min,
        has_compact_min,
        forced_self,
        witness_graph,
    };
    let retained = active_card_state_bytes(&state);
    guard.release_to(state_mark.saturating_add(retained));
    Some(state)
}

/// Checks whether a clause `body -> head` is already satisfied in `st.subs` or already
/// present (as a subset clause) in `st`'s clause store, polling `meter` across bounded spans.
/// Returns `None` if cooperative cancellation / work-budget stop fired mid-scan.
fn clause_already_covered<S: Sink>(
    st: &State,
    body: &[Lit],
    head: &[Lit],
    meter: &Meter,
    guard: &mut Guard<'_, S>,
) -> Option<bool> {
    if guard.stopped() {
        return None;
    }
    if head
        .iter()
        .any(|l| l.kind() == X && (l.atom() == TOP || st.subs.contains(&l.atom())))
    {
        return Some(true);
    }
    if let Some(d) = dl(st) {
        for (ci, s) in d.store.clauses.iter().enumerate() {
            if (ci & 31) == 31 && !meter.read_mut(32, guard) {
                return None;
            }
            if d.store.is_dead(ci) {
                continue;
            }
            if s.c.body().len() <= body.len()
                && s.c.head().len() <= head.len()
                && s.c.body().iter().all(|b| body.contains(b))
                && s.c.head().iter().all(|h| head.contains(h))
            {
                return Some(true);
            }
        }
    }
    Some(false)
}

/// Emits a resolved clause `(body, head)` into `found`/`guard`, preserving `found.extra_bytes()`
/// so caller-owned live scratch remains admitted through its lifetime.
fn emit_resolved_clause<S: Sink>(
    body: &[Lit],
    head: &[Lit],
    found: &mut Found,
    guard: &mut Guard<'_, S>,
) -> AlgebraicOutcome {
    if body.is_empty() && head.is_empty() {
        guard.me(Concl::Sub(BOTTOM));
        return AlgebraicOutcome::Clash;
    }
    if body.is_empty() && head.len() == 1 && head[0].kind() == X {
        let atom = head[0].atom();
        guard.me(Concl::Sub(atom));
        return if atom == BOTTOM {
            AlgebraicOutcome::Clash
        } else {
            AlgebraicOutcome::Continue
        };
    }
    let Some(bytes) = side_exact_bytes(body.len(), head.len()) else {
        guard.speculative_overflow();
        return AlgebraicOutcome::Stopped;
    };
    let ok = found.push_admitted(bytes, || (body.to_vec(), head.to_vec()), guard);
    if ok {
        AlgebraicOutcome::Continue
    } else {
        AlgebraicOutcome::Stopped
    }
}

/// Derives incompatibilities and forced overlap obligations against conditional cardinality
/// holders (including compact minima under unresolved disjunctions) by testing unary and
/// multi-clause refutations against the context's active unit constraints and intrinsic
/// background upper bounds.
#[allow(clippy::too_many_arguments)]
fn resolve_conditional_holders<S: Sink>(
    card: &super::dl_card::CardIx,
    st: &State,
    active: &ActiveCardState,
    reachable_roles: &FxHashSet<Role>,
    has_bg_ub: bool,
    only_clause: Option<usize>,
    meter: &Meter,
    found: &mut Found,
    guard: &mut Guard<'_, S>,
) -> AlgebraicOutcome {
    use super::dl_card::{
        CardKind, QcrExtra, QcrIncomplete, QcrOutcome, SolveBudget, hash_table_bytes,
        solve_qcr_with_retained_hooks,
    };

    let Some(d) = dl(st) else {
        return AlgebraicOutcome::Continue;
    };
    let is_card_holder =
        |h: Ex| card.by_holder.contains_key(&h) || card.universals.contains_key(&h);
    let base_extra = found.extra_bytes();
    let cond_mark = guard.bytes();

    // When a single disjunctive clause arrived and no compact minima exist in the ontology,
    // Step B (multi-clause compact combinations) cannot run and Step A only depends on the new
    // clause's own conditional holders against the unchanged active unit state.
    let scan_single = only_clause.filter(|_| card.compact_min_holders.is_empty());

    // Collect live clauses that carry at least one conditional cardinality holder in their head.
    let mut clause_holders: Vec<(usize, Vec<Ex>)> = Vec::new();
    let mut unique_holders: Vec<Ex> = Vec::new();
    let mut any_cond_compact_min = false;
    let mut any_cond_max = false;

    let (start_ci, end_ci) = match scan_single {
        Some(ci) if ci < d.store.clauses.len() => (ci, ci + 1),
        Some(_) => (0, 0),
        None => (0, d.store.clauses.len()),
    };

    for ci in start_ci..end_ci {
        let s = &d.store.clauses[ci];
        if scan_single.is_none() && ci.is_multiple_of(64) && !meter.read_mut(1, guard) {
            drop(clause_holders);
            drop(unique_holders);
            guard.release_to(cond_mark);
            return AlgebraicOutcome::Stopped;
        }
        if d.store.is_dead(ci) || s.c.head().len() < 2 {
            continue;
        }
        // Skip clauses already satisfied unconditionally in `st.subs`.
        if s.c
            .head()
            .iter()
            .any(|l| l.kind() == X && (l.atom() == TOP || st.subs.contains(&l.atom())))
        {
            continue;
        }
        let mut hs = Vec::new();
        for &l in s.c.head() {
            if l.kind() == X {
                let h = l.atom();
                if is_card_holder(h) && !st.subs.contains(&h) {
                    if hs.len() == hs.capacity() {
                        let grow = hs
                            .capacity()
                            .saturating_mul(2)
                            .max(4)
                            .saturating_mul(std::mem::size_of::<Ex>());
                        if !guard.admit_add(grow) {
                            drop(hs);
                            drop(clause_holders);
                            drop(unique_holders);
                            guard.release_to(cond_mark);
                            return AlgebraicOutcome::Stopped;
                        }
                    }
                    hs.push(h);
                    if !unique_holders.contains(&h) {
                        if unique_holders.len() == unique_holders.capacity() {
                            let grow = unique_holders
                                .capacity()
                                .saturating_mul(2)
                                .max(4)
                                .saturating_mul(std::mem::size_of::<Ex>());
                            if !guard.admit_add(grow) {
                                drop(hs);
                                drop(clause_holders);
                                drop(unique_holders);
                                guard.release_to(cond_mark);
                                return AlgebraicOutcome::Stopped;
                            }
                        }
                        unique_holders.push(h);
                    }
                    if card.compact_min_holders.contains(&h) {
                        any_cond_compact_min = true;
                    }
                    if card.universals.contains_key(&h)
                        || card.by_holder.get(&h).is_some_and(|ids| {
                            ids.iter()
                                .any(|&id| card.premises[id as usize].kind == CardKind::Max)
                        })
                    {
                        any_cond_max = true;
                    }
                }
            }
        }
        if !hs.is_empty() {
            let vec_grow = if clause_holders.len() == clause_holders.capacity() {
                clause_holders
                    .capacity()
                    .saturating_mul(2)
                    .max(4)
                    .saturating_mul(std::mem::size_of::<(usize, Vec<Ex>)>())
            } else {
                0
            };
            if vec_grow > 0 && !guard.admit_add(vec_grow) {
                drop(hs);
                drop(clause_holders);
                drop(unique_holders);
                guard.release_to(cond_mark);
                return AlgebraicOutcome::Stopped;
            }
            clause_holders.push((ci, hs));
        }
    }

    if unique_holders.is_empty() {
        drop(clause_holders);
        drop(unique_holders);
        guard.release_to(cond_mark);
        return AlgebraicOutcome::Continue;
    }

    let active_clone_bytes = card_cons_bytes(&active.cons).saturating_add(hash_table_bytes(
        active.roles.len(),
        std::mem::size_of::<Role>(),
    ));
    let has_atom_caps = !card.bg.atom_caps.is_empty();

    // Step A: Unary conditional refutation & forced overlap propagation against active unit
    // constraints and intrinsic background upper bounds (e.g. nominal capacities on compact minima).
    let mut refuted: FxHashSet<Ex> = FxHashSet::default();
    let mut cond_overlaps: Vec<(Ex, Vec<Vec<Ex>>)> = Vec::new();
    let mut budget_holders: Vec<Ex> = Vec::new();
    if !active.cons.is_empty()
        || active.forced_self.is_some()
        || (has_bg_ub && (any_cond_compact_min || active.has_compact_min))
    {
        for &h in &unique_holders {
            let h_interacts = card.compact_min_holders.contains(&h)
                || card.by_holder.get(&h).is_some_and(|ids| {
                    ids.iter()
                        .any(|&id| reachable_roles.contains(&card.premises[id as usize].role))
                })
                || card
                    .universals
                    .get(&h)
                    .is_some_and(|(r, _)| reachable_roles.contains(r));
            if !h_interacts {
                continue;
            }
            let test_mark = guard.bytes();
            if active_clone_bytes > 0 && !guard.admit_add(active_clone_bytes) {
                drop(refuted);
                drop(cond_overlaps);
                drop(budget_holders);
                drop(clause_holders);
                drop(unique_holders);
                guard.release_to(cond_mark);
                return AlgebraicOutcome::Stopped;
            }
            let mut test_cons = active.cons.clone();
            let mut tmp_roles = active.roles.clone();
            let mut tmp_max = active.has_max;
            let mut tmp_min = active.has_min;
            let mut tmp_compact = active.has_compact_min;
            if !holder_constraints(
                card,
                h,
                &mut test_cons,
                &mut tmp_roles,
                &mut tmp_max,
                &mut tmp_min,
                &mut tmp_compact,
                guard,
            ) {
                drop(test_cons);
                drop(tmp_roles);
                drop(refuted);
                drop(cond_overlaps);
                drop(budget_holders);
                drop(clause_holders);
                drop(unique_holders);
                guard.release_to(cond_mark);
                return AlgebraicOutcome::Stopped;
            }
            if !tmp_max && !(tmp_compact && has_bg_ub) {
                drop(test_cons);
                drop(tmp_roles);
                guard.release_to(test_mark);
                continue;
            }
            let cond_extra = QcrExtra {
                forced_self: active.forced_self.as_ref(),
                covered_overlaps: Some(&card.subset_exists),
                already_active_ex: Some(&st.subs),
                witness_graph: (!active.witness_graph.is_empty()).then_some(&active.witness_graph),
                verify_overlaps: tmp_compact && (tmp_max || has_atom_caps),
            };
            let (outcome, retained_out) = {
                let mut hooks = GuardHooks { guard, meter };
                solve_qcr_with_retained_hooks(
                    &test_cons,
                    &[],
                    &card.bg,
                    SolveBudget::default(),
                    cond_extra,
                    &mut hooks,
                )
            };
            drop(test_cons);
            drop(tmp_roles);
            // Keep `retained_out` bytes charged on `guard` while `outcome` is live.
            guard.release_to(test_mark.saturating_add(retained_out));
            match outcome {
                QcrOutcome::Unsat => {
                    let grow = hash_table_bytes(
                        refuted.len().saturating_add(1),
                        std::mem::size_of::<Ex>(),
                    );
                    if !refuted.contains(&h) && !guard.admit_add(grow) {
                        drop(refuted);
                        drop(cond_overlaps);
                        drop(budget_holders);
                        drop(clause_holders);
                        drop(unique_holders);
                        guard.release_to(cond_mark);
                        return AlgebraicOutcome::Stopped;
                    }
                    refuted.insert(h);
                }
                QcrOutcome::Sat {
                    entailed,
                    forced_overlap_disjs,
                    incomplete: Some(QcrIncomplete::Stopped),
                } => {
                    drop(entailed);
                    drop(forced_overlap_disjs);
                    drop(refuted);
                    drop(cond_overlaps);
                    drop(budget_holders);
                    drop(clause_holders);
                    drop(unique_holders);
                    guard.release_to(cond_mark);
                    return AlgebraicOutcome::Stopped;
                }
                QcrOutcome::Sat {
                    entailed,
                    forced_overlap_disjs,
                    incomplete,
                } => {
                    drop(entailed);
                    if !forced_overlap_disjs.is_empty() {
                        // `forced_overlap_disjs` capacity is ALREADY admitted via `retained_out`;
                        // admit only `cond_overlaps` outer vector growth before pushing.
                        if !guard_admit_vec_push(&cond_overlaps, guard) {
                            drop(forced_overlap_disjs);
                            drop(refuted);
                            drop(cond_overlaps);
                            drop(budget_holders);
                            drop(clause_holders);
                            drop(unique_holders);
                            guard.release_to(cond_mark);
                            return AlgebraicOutcome::Stopped;
                        }
                        cond_overlaps.push((h, forced_overlap_disjs));
                    } else {
                        drop(forced_overlap_disjs);
                        guard.release_to(test_mark);
                    }
                    if incomplete == Some(QcrIncomplete::Budget) && tmp_compact {
                        if !guard_admit_vec_push(&budget_holders, guard) {
                            drop(refuted);
                            drop(cond_overlaps);
                            drop(budget_holders);
                            drop(clause_holders);
                            drop(unique_holders);
                            guard.release_to(cond_mark);
                            return AlgebraicOutcome::Stopped;
                        }
                        budget_holders.push(h);
                    }
                }
            }
        }
    }

    if !refuted.is_empty() || !cond_overlaps.is_empty() {
        let mut to_emit: Vec<(Vec<Lit>, Vec<Lit>)> = Vec::new();
        let mut emitted_overlap_for: Vec<Ex> = Vec::new();
        for (ci, _) in &clause_holders {
            let s = &d.store.clauses[*ci];
            if !refuted.is_empty()
                && s.c
                    .head()
                    .iter()
                    .any(|l| l.kind() == X && refuted.contains(&l.atom()))
            {
                let vec_grow = if to_emit.len() == to_emit.capacity() {
                    to_emit
                        .capacity()
                        .saturating_mul(2)
                        .max(4)
                        .saturating_mul(std::mem::size_of::<(Vec<Lit>, Vec<Lit>)>())
                } else {
                    0
                };
                let est = vec_grow.saturating_add(
                    s.c.body()
                        .len()
                        .saturating_add(s.c.head().len())
                        .saturating_mul(std::mem::size_of::<Lit>()),
                );
                if est > 0 && !guard.admit_add(est) {
                    drop(emitted_overlap_for);
                    drop(to_emit);
                    drop(refuted);
                    drop(cond_overlaps);
                    drop(budget_holders);
                    drop(clause_holders);
                    drop(unique_holders);
                    guard.release_to(cond_mark);
                    return AlgebraicOutcome::Stopped;
                }
                let body = s.c.body().to_vec();
                let head: Vec<Lit> =
                    s.c.head()
                        .iter()
                        .copied()
                        .filter(|l| !(l.kind() == X && refuted.contains(&l.atom())))
                        .collect();
                let Some(covered) = clause_already_covered(st, &body, &head, meter, guard) else {
                    drop(body);
                    drop(head);
                    drop(emitted_overlap_for);
                    drop(to_emit);
                    drop(refuted);
                    drop(cond_overlaps);
                    drop(budget_holders);
                    drop(clause_holders);
                    drop(unique_holders);
                    guard.release_to(cond_mark);
                    return AlgebraicOutcome::Stopped;
                };
                if !covered {
                    to_emit.push((body, head));
                }
            }
            for (h, disjs) in &cond_overlaps {
                if refuted.contains(h) {
                    continue;
                }
                let hlit = Lit::x(*h);
                if !s.c.head().contains(&hlit) {
                    continue;
                }
                for disj in disjs {
                    let vec_grow = if to_emit.len() == to_emit.capacity() {
                        to_emit
                            .capacity()
                            .saturating_mul(2)
                            .max(4)
                            .saturating_mul(std::mem::size_of::<(Vec<Lit>, Vec<Lit>)>())
                    } else {
                        0
                    };
                    let est = vec_grow.saturating_add(
                        s.c.body()
                            .len()
                            .saturating_add(s.c.head().len())
                            .saturating_add(disj.len())
                            .saturating_mul(std::mem::size_of::<Lit>()),
                    );
                    if est > 0 && !guard.admit_add(est) {
                        drop(emitted_overlap_for);
                        drop(to_emit);
                        drop(refuted);
                        drop(cond_overlaps);
                        drop(budget_holders);
                        drop(clause_holders);
                        drop(unique_holders);
                        guard.release_to(cond_mark);
                        return AlgebraicOutcome::Stopped;
                    }
                    let body = s.c.body().to_vec();
                    let mut head: Vec<Lit> =
                        s.c.head().iter().copied().filter(|&l| l != hlit).collect();
                    for &ex in disj {
                        let lit = Lit::x(ex);
                        if !head.contains(&lit) {
                            head.push(lit);
                        }
                    }
                    let Some(covered) = clause_already_covered(st, &body, &head, meter, guard)
                    else {
                        drop(body);
                        drop(head);
                        drop(emitted_overlap_for);
                        drop(to_emit);
                        drop(refuted);
                        drop(cond_overlaps);
                        drop(budget_holders);
                        drop(clause_holders);
                        drop(unique_holders);
                        guard.release_to(cond_mark);
                        return AlgebraicOutcome::Stopped;
                    };
                    if !covered && !to_emit.iter().any(|(b, hd)| b == &body && hd == &head) {
                        to_emit.push((body, head));
                        if !emitted_overlap_for.contains(h) {
                            if !guard_admit_vec_push(&emitted_overlap_for, guard) {
                                drop(emitted_overlap_for);
                                drop(to_emit);
                                drop(refuted);
                                drop(cond_overlaps);
                                drop(budget_holders);
                                drop(clause_holders);
                                drop(unique_holders);
                                guard.release_to(cond_mark);
                                return AlgebraicOutcome::Stopped;
                            }
                            emitted_overlap_for.push(*h);
                        }
                    }
                }
            }
        }
        if budget_holders
            .iter()
            .any(|h| !refuted.contains(h) && !emitted_overlap_for.contains(h))
        {
            found.over = true;
        }
        drop(refuted);
        drop(cond_overlaps);
        drop(budget_holders);
        drop(emitted_overlap_for);
        drop(clause_holders);
        drop(unique_holders);
        // Keep `to_emit` + caller's `active` covered across `found.push_admitted`.
        let keep_extra = guard
            .bytes()
            .saturating_sub(found.held_bytes())
            .saturating_add(base_extra);
        found.set_extra_bytes(keep_extra);
        let mut out = AlgebraicOutcome::Continue;
        for (body, head) in to_emit {
            match emit_resolved_clause(&body, &head, found, guard) {
                AlgebraicOutcome::Continue => {}
                other => {
                    out = other;
                    break;
                }
            }
        }
        found.set_extra_bytes(base_extra);
        guard.release_to(found.held_bytes());
        return out;
    }
    if !budget_holders.is_empty() {
        found.over = true;
    }
    drop(budget_holders);

    // Step B: Multi-clause (`k >= 2`) incompatibility & overlap check when compact minima appear
    // under unresolved disjunctions alongside active, conditional, or intrinsic upper bounds.
    if (any_cond_compact_min || active.has_compact_min)
        && (active.has_max || any_cond_max || has_bg_ub)
        && clause_holders.len() >= 2
    {
        const MAX_COMBOS: usize = 16;
        let init_combo_b = std::mem::size_of::<Vec<(usize, Ex)>>();
        if !guard.admit_add(init_combo_b) {
            drop(clause_holders);
            drop(unique_holders);
            guard.release_to(cond_mark);
            return AlgebraicOutcome::Stopped;
        }
        let mut combos: Vec<Vec<(usize, Ex)>> = vec![Vec::new()];
        let mut combo_overflow = false;
        let mut combo_stopped = false;
        for (ci, hs) in &clause_holders {
            let mut next: Vec<Vec<(usize, Ex)>> = Vec::new();
            for prefix in &combos {
                for &h in hs {
                    let elem_b = prefix
                        .len()
                        .saturating_add(1)
                        .saturating_mul(std::mem::size_of::<(usize, Ex)>());
                    if !guard_admit_vec_push(&next, guard) || !guard.admit_add(elem_b) {
                        combo_stopped = true;
                        break;
                    }
                    let mut c = Vec::with_capacity(prefix.len() + 1);
                    c.extend_from_slice(prefix);
                    c.push((*ci, h));
                    next.push(c);
                    if next.len() > MAX_COMBOS {
                        combo_overflow = true;
                        break;
                    }
                }
                if combo_overflow || combo_stopped {
                    break;
                }
            }
            if combo_stopped {
                drop(next);
                drop(combos);
                drop(clause_holders);
                drop(unique_holders);
                guard.release_to(cond_mark);
                return AlgebraicOutcome::Stopped;
            }
            if combo_overflow {
                drop(next);
                break;
            }
            combos = next;
        }
        if combo_overflow {
            found.over = true;
            drop(combos);
            drop(clause_holders);
            drop(unique_holders);
            guard.release_to(cond_mark);
            return AlgebraicOutcome::Continue;
        }

        let mut to_emit: Vec<(Vec<Lit>, Vec<Lit>)> = Vec::new();
        for combo in &combos {
            let test_combo = |subset: &[(usize, Ex)],
                              guard: &mut Guard<'_, S>|
             -> Result<(QcrOutcome, usize), ()> {
                let mark = guard.bytes();
                if active_clone_bytes > 0 && !guard.admit_add(active_clone_bytes) {
                    return Err(());
                }
                let mut test_cons = active.cons.clone();
                let mut tmp_roles = active.roles.clone();
                let mut tmp_max = active.has_max;
                let mut tmp_min = active.has_min;
                let mut tmp_compact = active.has_compact_min;
                for &(_, h) in subset {
                    if !holder_constraints(
                        card,
                        h,
                        &mut test_cons,
                        &mut tmp_roles,
                        &mut tmp_max,
                        &mut tmp_min,
                        &mut tmp_compact,
                        guard,
                    ) {
                        drop(test_cons);
                        drop(tmp_roles);
                        guard.release_to(mark);
                        return Err(());
                    }
                }
                if !tmp_max && !(tmp_compact && has_bg_ub) {
                    drop(test_cons);
                    drop(tmp_roles);
                    guard.release_to(mark);
                    return Ok((
                        QcrOutcome::Sat {
                            entailed: Vec::new(),
                            forced_overlap_disjs: Vec::new(),
                            incomplete: None,
                        },
                        0,
                    ));
                }
                let combo_extra = QcrExtra {
                    forced_self: active.forced_self.as_ref(),
                    covered_overlaps: Some(&card.subset_exists),
                    already_active_ex: Some(&st.subs),
                    witness_graph: (!active.witness_graph.is_empty())
                        .then_some(&active.witness_graph),
                    verify_overlaps: tmp_compact && (tmp_max || has_atom_caps),
                };
                let (out, retained) = {
                    let mut hooks = GuardHooks { guard, meter };
                    solve_qcr_with_retained_hooks(
                        &test_cons,
                        &[],
                        &card.bg,
                        SolveBudget::default(),
                        combo_extra,
                        &mut hooks,
                    )
                };
                drop(test_cons);
                drop(tmp_roles);
                guard.release_to(mark.saturating_add(retained));
                Ok((out, retained))
            };

            let combo_mark = guard.bytes();
            match test_combo(combo, guard) {
                Err(()) => {
                    drop(to_emit);
                    drop(combos);
                    drop(clause_holders);
                    drop(unique_holders);
                    guard.release_to(cond_mark);
                    return AlgebraicOutcome::Stopped;
                }
                Ok((
                    QcrOutcome::Sat {
                        entailed,
                        forced_overlap_disjs,
                        incomplete: Some(QcrIncomplete::Stopped),
                    },
                    _,
                )) => {
                    drop(entailed);
                    drop(forced_overlap_disjs);
                    drop(to_emit);
                    drop(combos);
                    drop(clause_holders);
                    drop(unique_holders);
                    guard.release_to(cond_mark);
                    return AlgebraicOutcome::Stopped;
                }
                Ok((
                    QcrOutcome::Sat {
                        entailed,
                        forced_overlap_disjs,
                        incomplete,
                    },
                    _,
                )) => {
                    drop(entailed);
                    let mut combo_emitted = false;
                    if !forced_overlap_disjs.is_empty() {
                        for disj in forced_overlap_disjs {
                            let vec_grow = if to_emit.len() == to_emit.capacity() {
                                to_emit
                                    .capacity()
                                    .saturating_mul(2)
                                    .max(4)
                                    .saturating_mul(std::mem::size_of::<(Vec<Lit>, Vec<Lit>)>())
                            } else {
                                0
                            };
                            let lits_est: usize = combo
                                .iter()
                                .map(|&(ci, _)| {
                                    let s = &d.store.clauses[ci];
                                    s.c.body().len().saturating_add(s.c.head().len())
                                })
                                .sum::<usize>()
                                .saturating_add(disj.len());
                            let est = vec_grow.saturating_add(
                                lits_est
                                    .saturating_mul(std::mem::size_of::<Lit>())
                                    .saturating_mul(2),
                            );
                            if est > 0 && !guard.admit_add(est) {
                                drop(disj);
                                drop(to_emit);
                                drop(combos);
                                drop(clause_holders);
                                drop(unique_holders);
                                guard.release_to(cond_mark);
                                return AlgebraicOutcome::Stopped;
                            }
                            let mut body: Vec<Lit> = Vec::with_capacity(lits_est);
                            let mut head: Vec<Lit> = Vec::with_capacity(lits_est);
                            for &(ci, h) in combo {
                                let s = &d.store.clauses[ci];
                                body.extend_from_slice(s.c.body());
                                let hlit = Lit::x(h);
                                for &l in s.c.head() {
                                    if l != hlit {
                                        head.push(l);
                                    }
                                }
                            }
                            for ex in disj {
                                head.push(Lit::x(ex));
                            }
                            body.sort_unstable();
                            body.dedup();
                            head.sort_unstable();
                            head.dedup();
                            if !body.iter().any(|b| head.binary_search(b).is_ok()) {
                                let Some(covered) =
                                    clause_already_covered(st, &body, &head, meter, guard)
                                else {
                                    drop(body);
                                    drop(head);
                                    drop(to_emit);
                                    drop(combos);
                                    drop(clause_holders);
                                    drop(unique_holders);
                                    guard.release_to(cond_mark);
                                    return AlgebraicOutcome::Stopped;
                                };
                                if !covered {
                                    to_emit.push((body, head));
                                    combo_emitted = true;
                                }
                            }
                        }
                    } else {
                        drop(forced_overlap_disjs);
                        guard.release_to(combo_mark);
                    }
                    if incomplete == Some(QcrIncomplete::Budget) && !combo_emitted {
                        found.over = true;
                    }
                }
                Ok((QcrOutcome::Unsat, _)) => {
                    // Shrink `combo` by greedy deletion to find a minimal unsatisfiable subset.
                    let mus_b = combo
                        .len()
                        .saturating_mul(std::mem::size_of::<(usize, Ex)>());
                    if mus_b > 0 && !guard.admit_add(mus_b) {
                        drop(to_emit);
                        drop(combos);
                        drop(clause_holders);
                        drop(unique_holders);
                        guard.release_to(cond_mark);
                        return AlgebraicOutcome::Stopped;
                    }
                    let mut mus = combo.clone();
                    let mut i = 0;
                    while i < mus.len() && mus.len() > 2 {
                        let trial_mark = guard.bytes();
                        let trial_b = mus.len().saturating_mul(std::mem::size_of::<(usize, Ex)>());
                        if trial_b > 0 && !guard.admit_add(trial_b) {
                            drop(mus);
                            drop(to_emit);
                            drop(combos);
                            drop(clause_holders);
                            drop(unique_holders);
                            guard.release_to(cond_mark);
                            return AlgebraicOutcome::Stopped;
                        }
                        let mut trial = mus.clone();
                        trial.remove(i);
                        match test_combo(&trial, guard) {
                            Err(()) => {
                                drop(trial);
                                drop(mus);
                                drop(to_emit);
                                drop(combos);
                                drop(clause_holders);
                                drop(unique_holders);
                                guard.release_to(cond_mark);
                                return AlgebraicOutcome::Stopped;
                            }
                            Ok((QcrOutcome::Unsat, _)) => {
                                mus = trial;
                                // Old `mus` dropped; release its bytes back to `trial_mark`.
                                guard.release_to(trial_mark);
                            }
                            Ok((
                                QcrOutcome::Sat {
                                    entailed,
                                    forced_overlap_disjs,
                                    incomplete: Some(QcrIncomplete::Stopped),
                                },
                                _,
                            )) => {
                                drop(entailed);
                                drop(forced_overlap_disjs);
                                drop(trial);
                                drop(mus);
                                drop(to_emit);
                                drop(combos);
                                drop(clause_holders);
                                drop(unique_holders);
                                guard.release_to(cond_mark);
                                return AlgebraicOutcome::Stopped;
                            }
                            Ok((
                                QcrOutcome::Sat {
                                    entailed,
                                    forced_overlap_disjs,
                                    ..
                                },
                                _,
                            )) => {
                                drop(entailed);
                                drop(forced_overlap_disjs);
                                drop(trial);
                                guard.release_to(trial_mark);
                                i += 1;
                            }
                        }
                    }
                    // Hyper-resolve the clauses in `mus`: `(⋃ body_j) → ⋃ (head_j \ {h_j})`.
                    let vec_grow = if to_emit.len() == to_emit.capacity() {
                        to_emit
                            .capacity()
                            .saturating_mul(2)
                            .max(4)
                            .saturating_mul(std::mem::size_of::<(Vec<Lit>, Vec<Lit>)>())
                    } else {
                        0
                    };
                    let lits_est: usize = mus
                        .iter()
                        .map(|&(ci, _)| {
                            let s = &d.store.clauses[ci];
                            s.c.body().len().saturating_add(s.c.head().len())
                        })
                        .sum::<usize>();
                    let est = vec_grow.saturating_add(
                        lits_est
                            .saturating_mul(std::mem::size_of::<Lit>())
                            .saturating_mul(2),
                    );
                    if est > 0 && !guard.admit_add(est) {
                        drop(mus);
                        drop(to_emit);
                        drop(combos);
                        drop(clause_holders);
                        drop(unique_holders);
                        guard.release_to(cond_mark);
                        return AlgebraicOutcome::Stopped;
                    }
                    let mut body: Vec<Lit> = Vec::with_capacity(lits_est);
                    let mut head: Vec<Lit> = Vec::with_capacity(lits_est);
                    for &(ci, h) in &mus {
                        let s = &d.store.clauses[ci];
                        body.extend_from_slice(s.c.body());
                        let hlit = Lit::x(h);
                        for &l in s.c.head() {
                            if l != hlit {
                                head.push(l);
                            }
                        }
                    }
                    drop(mus);
                    body.sort_unstable();
                    body.dedup();
                    head.sort_unstable();
                    head.dedup();
                    if !body.iter().any(|b| head.binary_search(b).is_ok()) {
                        let Some(covered) = clause_already_covered(st, &body, &head, meter, guard)
                        else {
                            drop(body);
                            drop(head);
                            drop(to_emit);
                            drop(combos);
                            drop(clause_holders);
                            drop(unique_holders);
                            guard.release_to(cond_mark);
                            return AlgebraicOutcome::Stopped;
                        };
                        if !covered {
                            to_emit.push((body, head));
                        }
                    }
                }
            }
        }
        drop(combos);
        drop(clause_holders);
        drop(unique_holders);
        let keep_extra = guard
            .bytes()
            .saturating_sub(found.held_bytes())
            .saturating_add(base_extra);
        found.set_extra_bytes(keep_extra);
        let mut out = AlgebraicOutcome::Continue;
        for (body, head) in to_emit {
            match emit_resolved_clause(&body, &head, found, guard) {
                AlgebraicOutcome::Continue => {}
                other => {
                    out = other;
                    break;
                }
            }
        }
        found.set_extra_bytes(base_extra);
        guard.release_to(found.held_bytes());
        return out;
    }

    drop(clause_holders);
    drop(unique_holders);
    guard.release_to(cond_mark);
    AlgebraicOutcome::Continue
}

/// Evaluates the context's active unit cardinality constraints (`≥n R.C`, `≤m R.D`, `∀R.G`,
/// `∃R.C`, `Self(R)`, and rooted local edges) using the exact Venn-region LP/ILP solver
/// (`dl_card::solve_qcr_with_hooks`), and resolves incompatible conditional holders under
/// unresolved disjunctions.
fn algebraic_card<S: Sink>(
    ix: &Index,
    card: &super::dl_card::CardIx,
    st: &State,
    d: Ex,
    found: &mut Found,
    guard: &mut Guard<'_, S>,
) -> AlgebraicOutcome {
    let h = ix.head(d);
    let triggers = card.by_holder.contains_key(&d)
        || card.target_guards.contains(&d)
        || card.universals.contains_key(&d)
        || matches!(
            h.node,
            Node::Forall(r, g)
                if card.tracked_roles.contains(&r)
                    && (g == BOTTOM || card.ex_to_atom.contains_key(&g))
        )
        || matches!(h.node, Node::Exist(r, _) if card.tracked_roles.contains(&r))
        || card_self_loop(ix, card, h.node);
    if !triggers {
        if !card.ex_to_atom.contains_key(&d) && !card.disjoint_with_atom.contains_key(&d) {
            return AlgebraicOutcome::Continue;
        }
        match has_card_self(ix, card, st, guard) {
            Some(true) => {}
            Some(false) => return AlgebraicOutcome::Continue,
            None => return AlgebraicOutcome::Stopped,
        }
    }
    if guard.stopped() {
        return AlgebraicOutcome::Stopped;
    }
    algebraic_card_run(ix, card, st, found, guard)
}

/// Triggers conditional-holder resolution when a new unsatisfied disjunctive clause carrying
/// conditional cardinality holders arrives in `process()`. Unlike `algebraic_card_run`, this
/// skips re-solving the unchanged unit cardinality state and queries.
fn algebraic_card_on_disj_clause<S: Sink>(
    ix: &Index,
    card: &super::dl_card::CardIx,
    st: &State,
    clause_id: usize,
    found: &mut Found,
    guard: &mut Guard<'_, S>,
) -> AlgebraicOutcome {
    if guard.stopped() {
        return AlgebraicOutcome::Stopped;
    }
    let saved_extra = found.extra_bytes();
    let meter = Meter::new(Bill::Work);
    let Some(active) = collect_active_card_state(ix, card, st, &meter, guard) else {
        guard.release_to(found.held_bytes());
        let _ = finish_card_meter(meter, guard);
        return AlgebraicOutcome::Stopped;
    };
    let has_bg_ub = has_intrinsic_ub(card);
    if active.cons.is_empty() && active.forced_self.is_none() && card.compact_min_holders.is_empty()
    {
        drop(active);
        guard.release_to(found.held_bytes());
        if !finish_card_meter(meter, guard) {
            return AlgebraicOutcome::Stopped;
        }
        return AlgebraicOutcome::Continue;
    }
    let Some(reachable_roles) = compute_reachable_roles(card, &active.roles, guard) else {
        drop(active);
        guard.release_to(found.held_bytes());
        let _ = finish_card_meter(meter, guard);
        return AlgebraicOutcome::Stopped;
    };
    let active_extra = guard
        .bytes()
        .saturating_sub(found.held_bytes())
        .saturating_add(saved_extra);
    found.set_extra_bytes(active_extra);
    let out = resolve_conditional_holders(
        card,
        st,
        &active,
        &reachable_roles,
        has_bg_ub,
        Some(clause_id),
        &meter,
        found,
        guard,
    );
    drop(reachable_roles);
    drop(active);
    found.set_extra_bytes(saved_extra);
    guard.release_to(found.held_bytes());
    if !finish_card_meter(meter, guard) && !matches!(out, AlgebraicOutcome::Clash) {
        return AlgebraicOutcome::Stopped;
    }
    out
}

/// The two sources of a named witness in `collect_active_card_state`. A class or
/// inequality received before its edge will be read when that edge arrives. Lookups
/// only borrow live units and never intern a role literal.
fn has_card_witness<S: Sink>(
    ix: &Index,
    card: &super::dl_card::CardIx,
    st: &State,
    id: u32,
    meter: &Meter,
    guard: &mut Guard<'_, S>,
) -> Option<bool> {
    for (i, &e) in st.subs.iter().enumerate() {
        if i.is_multiple_of(64) && !meter.read_mut(1, guard) {
            return None;
        }
        if let Node::Exist(r, f) = ix.head(e).node
            && card.tracked_roles.contains(&r)
            && ix.head(f).node == Node::Nominal(id)
        {
            return Some(true);
        }
    }
    let Some(d) = dl(st) else { return Some(false) };
    let inv = |r| dix(ix).inv(ix, r);
    for &r in &card.tracked_roles {
        if !meter.read_mut(1, guard) {
            return None;
        }
        let edge = XLit::Role(r, RTerm::X, RTerm::C(id));
        if let Some(l) = guard.dl().lits.get(edge, inv)
            && d.store.holds_unit(l, false)
        {
            return Some(true);
        }
    }
    Some(false)
}

fn card_self_loop(ix: &Index, card: &super::dl_card::CardIx, node: Node) -> bool {
    matches!(node, Node::SelfLoop(r) if card.tracked_roles.contains(&r)
        || ix.roles.inv(r).is_some_and(|i| card.tracked_roles.contains(&i)))
}

fn has_card_self<S: Sink>(
    ix: &Index,
    card: &super::dl_card::CardIx,
    st: &State,
    guard: &mut Guard<'_, S>,
) -> Option<bool> {
    let meter = Meter::new(Bill::Work);
    let found = st
        .subs
        .iter()
        .any(|&e| !meter.read_mut(1, guard) || card_self_loop(ix, card, ix.head(e).node));
    let stopped = meter.stopped();
    (finish_card_meter(meter, guard) && !stopped).then_some(found)
}

/// Whether a new unit changes a rooted witness, including its projected filler or
/// an edge of the pairwise-distinctness graph.
fn card_unit_trigger<S: Sink>(
    ix: &Index,
    card: &super::dl_card::CardIx,
    st: &State,
    v: XLit,
    meter: &Meter,
    guard: &mut Guard<'_, S>,
) -> Option<bool> {
    use RTerm::C;
    match v {
        XLit::Atom(e, C(id))
            if card.ex_to_atom.contains_key(&e)
                || card.disjoint_with_atom.contains_key(&e)
                || card.filler_disj_tags.contains_key(&e) =>
        {
            has_card_witness(ix, card, st, id, meter, guard)
        }
        XLit::Ne(C(a), C(b)) if a != b => Some(
            has_card_witness(ix, card, st, a, meter, guard)?
                && has_card_witness(ix, card, st, b, meter, guard)?,
        ),
        _ => Some(
            super::dl_root::count::local_edge(v, |r| dix(ix).inv(ix, r))
                .is_some_and(|(r, t)| matches!(t, C(_)) && card.tracked_roles.contains(&r)),
        ),
    }
}

fn algebraic_card_run<S: Sink>(
    ix: &Index,
    card: &super::dl_card::CardIx,
    st: &State,
    found: &mut Found,
    guard: &mut Guard<'_, S>,
) -> AlgebraicOutcome {
    use super::dl_card::{
        CardQuery, FillerExpr, QcrExtra, QcrIncomplete, QcrOutcome, SolveBudget,
        solve_qcr_with_retained_hooks,
    };

    let saved_extra = found.extra_bytes();
    let meter = Meter::new(Bill::Work);
    let Some(active) = collect_active_card_state(ix, card, st, &meter, guard) else {
        guard.release_to(found.held_bytes());
        let _ = finish_card_meter(meter, guard);
        return AlgebraicOutcome::Stopped;
    };

    let Some(reachable_roles) = compute_reachable_roles(card, &active.roles, guard) else {
        drop(active);
        guard.release_to(found.held_bytes());
        let _ = finish_card_meter(meter, guard);
        return AlgebraicOutcome::Stopped;
    };

    // Keep `active` + `reachable_roles` credit protected across any `found.push_admitted` calls.
    let active_extra = guard
        .bytes()
        .saturating_sub(found.held_bytes())
        .saturating_add(saved_extra);
    found.set_extra_bytes(active_extra);

    let has_bg_ub = has_intrinsic_ub(card);
    let has_atom_caps = !card.bg.atom_caps.is_empty();

    if active.cons.is_empty() && active.forced_self.is_none() && active.witness_graph.is_empty() {
        // Still check unary (intrinsic-bound) and multi-clause conditional incompatibilities.
        let out = resolve_conditional_holders(
            card,
            st,
            &active,
            &reachable_roles,
            has_bg_ub,
            None,
            &meter,
            found,
            guard,
        );
        drop(reachable_roles);
        drop(active);
        found.set_extra_bytes(saved_extra);
        guard.release_to(found.held_bytes());
        if !finish_card_meter(meter, guard) && !matches!(out, AlgebraicOutcome::Clash) {
            return AlgebraicOutcome::Stopped;
        }
        return out;
    }

    // Collect relevant queries: targets whose role interacts with `reachable_roles` and whose
    // head is not yet satisfied, plus pre-interned positive subset existentials when an upper bound is active.
    enum Action {
        Target(usize),
        Exist(Ex),
    }
    let mut actions: Vec<Action> = Vec::new();
    let mut queries: Vec<CardQuery> = Vec::new();
    let mut any_large_query = false;

    for &r in &reachable_roles {
        let Some(tids) = card.targets_by_role.get(&r) else {
            continue;
        };
        for &tid in tids {
            let t = &card.targets[tid as usize];
            if let Some(g) = t.guard
                && !st.subs.contains(&g)
            {
                continue;
            }
            if t.head.iter().any(|h| *h == TOP || st.subs.contains(h)) {
                continue;
            }
            if !guard_admit_vec_push(&actions, guard)
                || !guard_admit_vec_push(&queries, guard)
                || !guard.admit_add(t.query.filler().bytes())
            {
                drop(queries);
                drop(actions);
                drop(reachable_roles);
                drop(active);
                found.set_extra_bytes(saved_extra);
                guard.release_to(found.held_bytes());
                let _ = finish_card_meter(meter, guard);
                return AlgebraicOutcome::Stopped;
            }
            let qn = match t.query {
                CardQuery::AtLeast { n, .. }
                | CardQuery::AtMost { n, .. }
                | CardQuery::Exact { n, .. } => n,
            };
            if qn > AT_MOST_WIDEST as u64 {
                any_large_query = true;
            }
            actions.push(Action::Target(tid as usize));
            queries.push(t.query.clone());
        }
    }

    if (active.has_max || has_atom_caps) && active.has_min {
        for (r, pos_subset, neg_subset, ex) in &card.subset_exists {
            if !neg_subset.is_empty() || pos_subset.is_empty() {
                continue;
            }
            if active.roles.contains(r) && !st.subs.contains(ex) {
                let filler_est = if pos_subset.len() == 1 {
                    0
                } else {
                    pos_subset
                        .len()
                        .saturating_mul(std::mem::size_of::<FillerExpr>())
                        .saturating_mul(2)
                };
                if !guard_admit_vec_push(&actions, guard)
                    || !guard_admit_vec_push(&queries, guard)
                    || (filler_est > 0 && !guard.admit_add(filler_est))
                {
                    drop(queries);
                    drop(actions);
                    drop(reachable_roles);
                    drop(active);
                    found.set_extra_bytes(saved_extra);
                    guard.release_to(found.held_bytes());
                    let _ = finish_card_meter(meter, guard);
                    return AlgebraicOutcome::Stopped;
                }
                let filler = if pos_subset.len() == 1 {
                    FillerExpr::Atom(pos_subset[0])
                } else {
                    FillerExpr::and(pos_subset.iter().map(|&a| FillerExpr::Atom(a)).collect())
                };
                actions.push(Action::Exist(*ex));
                queries.push(CardQuery::AtLeast {
                    role: *r,
                    filler,
                    n: 1,
                });
            }
        }
    }

    // Fast skip when neither explicit upper bounds nor compact minima with intrinsic upper bounds
    // can clash and no queries exist.
    let active_can_clash = active.has_max || (active.has_compact_min && has_bg_ub);
    if !active_can_clash && queries.is_empty() {
        drop(queries);
        drop(actions);
        guard.release_to(found.held_bytes());
        let out = resolve_conditional_holders(
            card,
            st,
            &active,
            &reachable_roles,
            has_bg_ub,
            None,
            &meter,
            found,
            guard,
        );
        drop(reachable_roles);
        drop(active);
        found.set_extra_bytes(saved_extra);
        guard.release_to(found.held_bytes());
        if !finish_card_meter(meter, guard) && !matches!(out, AlgebraicOutcome::Clash) {
            return AlgebraicOutcome::Stopped;
        }
        return out;
    }

    let extra = QcrExtra {
        forced_self: active.forced_self.as_ref(),
        covered_overlaps: Some(&card.subset_exists),
        already_active_ex: Some(&st.subs),
        witness_graph: (!active.witness_graph.is_empty()).then_some(&active.witness_graph),
        verify_overlaps: active.has_compact_min && (active.has_max || has_atom_caps),
    };

    let (outcome, _retained_out) = {
        let mut hooks = GuardHooks {
            guard,
            meter: &meter,
        };
        solve_qcr_with_retained_hooks(
            &active.cons,
            &queries,
            &card.bg,
            SolveBudget::default(),
            extra,
            &mut hooks,
        )
    };

    match outcome {
        QcrOutcome::Unsat => {
            drop(queries);
            drop(actions);
            drop(reachable_roles);
            drop(active);
            found.set_extra_bytes(saved_extra);
            guard.release_to(found.held_bytes());
            let _ = finish_card_meter(meter, guard);
            guard.me(Concl::Sub(BOTTOM));
            AlgebraicOutcome::Clash
        }
        QcrOutcome::Sat {
            entailed,
            forced_overlap_disjs,
            incomplete,
        } => {
            drop(queries);
            // `entailed` and `forced_overlap_disjs` ALREADY hold their retained admission on
            // `guard` from `solve_qcr_with_retained_hooks`; keep live `active`, `reachable_roles`,
            // `actions`, and output vectors covered across `found.push_admitted`.
            let emit_extra = guard
                .bytes()
                .saturating_sub(found.held_bytes())
                .saturating_add(active_extra);
            found.set_extra_bytes(emit_extra);
            let mut clash = false;
            let mut stopped = false;
            for qi in entailed {
                match actions[qi] {
                    Action::Exist(ex) => {
                        guard.me(Concl::Sub(ex));
                    }
                    Action::Target(ti) => {
                        let head = &card.targets[ti].head;
                        if head.len() == 1 {
                            let atom = head[0];
                            guard.me(Concl::Sub(atom));
                            if atom == BOTTOM {
                                clash = true;
                                break;
                            }
                        } else if !head.is_empty() {
                            let Some(bytes) = side_exact_bytes(0, head.len()) else {
                                guard.speculative_overflow();
                                stopped = true;
                                break;
                            };
                            let ok = found.push_admitted(
                                bytes,
                                || (Vec::new(), head.iter().map(|&a| Lit::x(a)).collect()),
                                guard,
                            );
                            if !ok {
                                stopped = true;
                                break;
                            }
                        }
                    }
                }
            }
            let mut emitted_overlap = false;
            if !clash && !stopped {
                for disj in forced_overlap_disjs {
                    let head_b = disj.len().saturating_mul(std::mem::size_of::<Lit>());
                    if head_b > 0 && !guard.admit_add(head_b) {
                        drop(disj);
                        stopped = true;
                        break;
                    }
                    let head: Vec<Lit> = disj.into_iter().map(Lit::x).collect();
                    let Some(covered) = clause_already_covered(st, &[], &head, &meter, guard)
                    else {
                        drop(head);
                        stopped = true;
                        break;
                    };
                    if covered {
                        continue;
                    }
                    emitted_overlap = true;
                    match emit_resolved_clause(&[], &head, found, guard) {
                        AlgebraicOutcome::Continue => {}
                        AlgebraicOutcome::Clash => {
                            clash = true;
                            break;
                        }
                        AlgebraicOutcome::Stopped => {
                            stopped = true;
                            break;
                        }
                    }
                }
            } else {
                drop(forced_overlap_disjs);
            }
            drop(actions);
            found.set_extra_bytes(active_extra);
            guard.release_to(found.held_bytes());
            if clash {
                drop(reachable_roles);
                drop(active);
                found.set_extra_bytes(saved_extra);
                guard.release_to(found.held_bytes());
                let _ = finish_card_meter(meter, guard);
                return AlgebraicOutcome::Clash;
            }
            if stopped {
                drop(reachable_roles);
                drop(active);
                found.set_extra_bytes(saved_extra);
                guard.release_to(found.held_bytes());
                let _ = finish_card_meter(meter, guard);
                return AlgebraicOutcome::Stopped;
            }
            match incomplete {
                Some(QcrIncomplete::Stopped) => {
                    drop(reachable_roles);
                    drop(active);
                    found.set_extra_bytes(saved_extra);
                    guard.release_to(found.held_bytes());
                    let _ = finish_card_meter(meter, guard);
                    return AlgebraicOutcome::Stopped;
                }
                Some(QcrIncomplete::Budget)
                    if !emitted_overlap && (active.has_compact_min || any_large_query) =>
                {
                    found.over = true;
                    drop(reachable_roles);
                    drop(active);
                    found.set_extra_bytes(saved_extra);
                    guard.release_to(found.held_bytes());
                    let _ = finish_card_meter(meter, guard);
                    return AlgebraicOutcome::Continue;
                }
                Some(QcrIncomplete::Budget) | None => {}
            }
            // Also check conditional cardinality holders under unresolved disjunctions.
            let out = resolve_conditional_holders(
                card,
                st,
                &active,
                &reachable_roles,
                has_bg_ub,
                None,
                &meter,
                found,
                guard,
            );
            drop(reachable_roles);
            drop(active);
            found.set_extra_bytes(saved_extra);
            guard.release_to(found.held_bytes());
            if !finish_card_meter(meter, guard) && !matches!(out, AlgebraicOutcome::Clash) {
                return AlgebraicOutcome::Stopped;
            }
            out
        }
    }
}

/// Hyper of a rooted run's own clauses on a premise of `d(x)`: `N_u(x) → x ≈ u`, and
/// `M(x) → f_i(x) ≉ f_j(x)` for a minimum's holder M.
fn rooted_hyper<S: Sink>(
    ix: &Index,
    d: Ex,
    prem: &Side,
    found: &mut Found,
    guard: &mut Guard<'_, S>,
) -> bool {
    found.rule = "rhyper";
    use super::dl_clause::{RTerm, XLit};
    let dx = dix(ix);
    let inv = |r: Role| dx.inv(ix, r);
    if let Node::Nominal(u) = ix.head(d).node
        && let Made::Lit(e) = guard.dl().lits.lit(XLit::Eq(RTerm::X, RTerm::C(u)), inv)
    {
        let Some(bytes) = side_parts_bytes(prem, &[], &[], None, Some(e)) else {
            guard.speculative_overflow();
            return false;
        };
        if !found.push_admitted(bytes, || with_exact(prem, e), guard) {
            return false;
        }
    }
    holder_ne(ix, d, prem, found, guard)
}

/// Hyper of a minimum's holder `d` on a premise of `d(x)`: `M(x) → f_i(x) ≉ f_j(x)` for
/// each pair of its witnesses. A rooted run has these holders, and so does a run without
/// the root that counts a loop (item 1555), where the witnesses of one holder differ while
/// either may be the holder itself and two holders may share one. Each pair is a read of
/// a meter, so that a holder of 64 witnesses meets a check of the bounds.
pub(super) fn holder_ne<S: Sink>(
    ix: &Index,
    d: Ex,
    prem: &Side,
    found: &mut Found,
    guard: &mut Guard<'_, S>,
) -> bool {
    let Some(es) = dix(ix).ne_of.get(&d) else {
        return true;
    };
    found.rule = "holderne";
    let meter = Meter::checks();
    for (i, &a) in es.iter().enumerate() {
        for &b in &es[i + 1..] {
            if !meter.read(1, &*guard) {
                return false;
            }
            if let Made::Lit(n) = Lit::ne(Term::Fun(a), Term::Fun(b)) {
                let Some(bytes) = side_parts_bytes(prem, &[], &[], None, Some(n)) else {
                    guard.speculative_overflow();
                    return false;
                };
                if !found.push_admitted(bytes, || with_exact(prem, n), guard) {
                    return false;
                }
            }
        }
    }
    true
}

/// The context became unsatisfiable: its registered predecessors learn it.
pub fn bottom<S: Sink>(me: Ex, st: &mut State, out: &mut S) {
    super::dl_root::bottom(st, out);
    let Some(x) = dl(st) else { return };
    if x.dpreds.is_empty() {
        return;
    }
    let Some(id) = DlRun::empty_admitted(out) else {
        mark_interrupted(st);
        return;
    };
    let Some(x) = dl(st) else { return };
    for &(u, _) in &x.dpreds {
        out.send(u, Concl::PredC(me, id));
    }
}

/// The table id of the clause `s(y, x) → c(y)` of a propagation.
fn prop_id<S: Sink>(x: &mut DlSt, s: Role, c: Ex, out: &mut S) -> Option<u32> {
    if let Some(&id) = x.props.get(&(s, c)) {
        return Some(id);
    }
    let entry = std::mem::size_of::<((Role, Ex), u32)>();
    let bound = if x.props.len() >= x.props.capacity() {
        let Some(b) = next_hash_table_bytes(x.props.capacity(), entry) else {
            out.speculative_overflow();
            x.store.interrupted = true;
            return None;
        };
        b
    } else {
        0
    };
    let mut prop_guard = DlGuard::new(out);
    if bound > 0 && !prop_guard.admit_add(bound) {
        x.store.interrupted = true;
        return None;
    }
    let clause_bytes = std::mem::size_of::<Clause>() + 2 * std::mem::size_of::<Lit>();
    let Some(id) = super::dl_clause::push_clause_admitted(&mut prop_guard, clause_bytes, || {
        Clause::new(vec![Lit::ry(s)], vec![Lit::y(c)])
    }) else {
        x.store.interrupted = true;
        return None;
    };
    let before = x.props.capacity();
    x.props.insert((s, c), id);
    let delta =
        hash_table_bytes(x.props.capacity(), entry).saturating_sub(hash_table_bytes(before, entry));
    prop_guard.commit(delta);
    Some(id)
}

/// Sends the registered predecessors whose role is below `s` the clause `s(y, x) → c(y)`
/// of a propagation. With counting, a predecessor can hold other roles over this context
/// than the one it reaches it by, so every registered predecessor and every source of a
/// backward link whose role is not below s takes it.
fn props_to_dpreds<S: Sink>(ix: &Index, me: Ex, st: &mut State, s: Role, c: Ex, out: &mut S) {
    let counting = dix(ix).counting;
    if counting {
        let mut srcs: Vec<Ex> = Vec::new();
        for (r, v) in &st.back {
            if !ix.roles.sub(*r, s) {
                srcs.extend(v.list.iter().copied());
            }
        }
        if !srcs.is_empty() {
            let Some(x) = ds_admit(st, out) else { return };
            let Some(id) = prop_id(x, s, c, out) else {
                return;
            };
            for e in srcs {
                out.send(e, Concl::PredC(me, id));
            }
        }
    }
    let Some(x) = st.extra.as_mut().and_then(|x| x.dl.as_deref_mut()) else {
        return;
    };
    if x.dpreds.is_empty() {
        return;
    }
    let Some(id) = prop_id(x, s, c, out) else {
        return;
    };
    for &(u, e) in &x.dpreds {
        // a predecessor of a rooted run may reach the context over f_e(u) and finds the
        // role premises itself, with every role over f_e(u)
        if counting || dix(ix).root.is_some() || role_of(ix, e).is_some_and(|r| ix.roles.sub(r, s))
        {
            out.send(u, Concl::PredC(me, id));
        }
    }
}

/// Whether a link by `r` meets the role atoms of a clause's body. With counting every
/// clause goes to every predecessor, which resolves the role atoms with its own literals.
fn meets(ix: &Index, c: &Clause, r: Role) -> bool {
    dix(ix).counting
        || c.body()
            .iter()
            .filter(|l| l.kind() == RY)
            .all(|l| ix.roles.sub(r, l.atom()))
}

/// Whether a literal of a rooted run is ground: its terms are constants.
fn is_ground(v: super::dl_clause::XLit) -> bool {
    v.is_ground()
}

/// Whether every literal of `c` (both body and head) is a plain ground literal over
/// constants alone (no `x`, no `y`, no `f`), including the empty clause. Such a clause is
/// invariant under both ordinary `Pred` and rooted `root_pred` substitutions.
pub(super) fn constants_only(ix: &Index, dx: &DlIx, lits: &Lits, c: &Clause) -> bool {
    let inv = |r: Role| dx.inv(ix, r);
    let ok = |&l: &Lit| l.kind() == XL && is_ground(lits.view(l, inv));
    c.body().iter().all(ok) && c.head().iter().all(ok)
}

/// [`constants_only`] with `meter` reading each literal it visits, `None` once a check of
/// the run's bounds stopped it, for a scan that makes no other reads (item 1232).
fn constants_only_read<S: Sink + ?Sized>(
    ix: &Index,
    dx: &DlIx,
    lits: &Lits,
    c: &Clause,
    meter: &Meter,
    out: &S,
) -> Option<bool> {
    let inv = |r: Role| dx.inv(ix, r);
    let ok = |&l: &Lit| l.kind() == XL && is_ground(lits.view(l, inv));
    Some(meter.scan(c.body(), out, ok)? && meter.scan(c.head(), out, ok)?)
}

/// Whether a clause of a rooted run goes to the predecessors: its body holds atoms over x,
/// role atoms `s(y, x)` and ground literals, and every head literal is a predecessor
/// trigger or a role diagonal over y: an atom over y or a constant, a role atom between
/// x and y or between two constants, or an equality of x, y and constants. An inequality is
/// none. A role atom between x and a constant goes too, which Table 3 admits for the root
/// as predecessor and [`pred`] refuses for another.
pub(super) fn pred_ready(ix: &Index, dx: &DlIx, lits: &Lits, c: &Clause) -> bool {
    use super::dl_clause::XLit;
    let inv = |r: Role| dx.inv(ix, r);
    pred_body_ready(c, lits, inv)
        && c.head().iter().all(|&l| match l.kind() {
            Y | RY => true,
            XL => match lits.view(l, inv) {
                XLit::Atom(_, t) => matches!(t, RTerm::C(_)),
                XLit::Role(_, a, b) => matches!(
                    (a, b),
                    (RTerm::C(_), RTerm::C(_))
                        | (RTerm::X, RTerm::C(_))
                        | (RTerm::C(_), RTerm::X)
                        | (RTerm::Y, RTerm::Y)
                ),
                XLit::Eq(a, b) => [a, b]
                    .iter()
                    .all(|t| matches!(t, RTerm::X | RTerm::Y | RTerm::C(_))),
                // a ground literal goes whatever its form, as Table 3 has it
                XLit::Ne(a, b) => matches!((a, b), (RTerm::C(_), RTerm::C(_))),
            },
            _ => false,
        })
}

fn pred_body_ready(c: &Clause, lits: &Lits, inv: impl Fn(Role) -> Option<Role> + Copy) -> bool {
    c.body().iter().all(|&l| match l.kind() {
        X | RY => true,
        XL => is_ground(lits.view(l, inv)),
        _ => false,
    })
}

/// A hypothetical successor can return a mixed choice at the actual F = f_e(u).
/// Ordinary Pred refuses a packed x atom. Keep the sender's local Hyper enabled.
fn mixed_witness_return(ix: &Index, me: Ex, lits: &Lits, c: &Clause) -> bool {
    let dx = dix(ix);
    if !select_ground() || c.head().len() < 2 {
        return false;
    }
    let Some(&edge) = dx.of_hyp.get(&me) else {
        return false;
    };
    let inv = |r| dx.inv(ix, r);
    // An existential placed on a rooted witness can start another edge.
    // Limit that extra return to a choice guarded by this edge's own filler.
    // The packed order puts the local atom before the ground literal.
    if let ([guard], [choice, ground]) = (c.body(), c.head())
        && guard.kind() == X
        && choice.kind() == X
        && ground.kind() == XL
        && matches!(ix.head(edge).node, Node::Exist(_, filler) if filler == guard.atom())
        && let Node::Exist(_, filler) = ix.head(choice.atom()).node
        && matches!(ix.head(filler).node, Node::Class(_))
        && let XLit::Atom(k, RTerm::C(_)) = lits.view(*ground, inv)
        && matches!(ix.head(k).node, Node::Class(_))
    {
        return true;
    }
    let mut local = false;
    let mut ground = false;
    for &l in c.head() {
        match l.kind() {
            X if matches!(ix.head(l.atom()).node, Node::Class(_)) => local = true,
            XL if lits.view(l, inv).is_ground() => ground = true,
            _ => return false,
        }
    }
    local && ground && pred_body_ready(c, lits, inv)
}

/// The message that takes the stored clause `cid` from `me` to a predecessor: Pred, or,
/// when `fact` says that the clause is a unit the root delivered and the predecessor is
/// not the root, the root's own delivery of it (item 1061). A root unit that goes up by
/// Pred has an empty body and only constants (`pred_ready`), so Pred gives the
/// predecessor the same clause unchanged, and the root's message gives it that clause
/// with its provenance, keyed by the root's table id so that a predecessor takes it once
/// whichever successor sends it.
fn pred_msg(me: Ex, cid: u32, fact: bool) -> Concl {
    if fact {
        Concl::RPred(cid)
    } else {
        Concl::PredC(me, cid)
    }
}

/// The table id of a stored clause over the predecessor, `None` once it is dead or on
/// admission refusal.
pub(super) fn pred_id<S: Sink>(x: &mut DlSt, i: u32, out: &mut S) -> Option<u32> {
    if x.store.is_dead(i as usize) {
        return None;
    }
    if let Some(id) = x.store.clauses[i as usize].sent {
        return Some(id);
    }
    let clause_bytes = x.store.clauses[i as usize].c.bytes();
    let Some(id) = super::dl_clause::push_clause_admitted(out, clause_bytes, || {
        x.store.clauses[i as usize].c.clone()
    }) else {
        x.store.interrupted = true;
        return None;
    };
    x.store.clauses[i as usize].sent = Some(id);
    Some(id)
}

/// A new backward link from `e` by `r`: the source takes the clauses over the predecessor
/// that the role meets, and with counting the propagations whose role is not above r.
pub fn back<S: Sink>(ix: &Index, me: Ex, st: &mut State, e: Ex, r: Role, out: &mut S) {
    let dx = dix(ix);
    if dx.counting {
        let props: Vec<(Role, Ex)> = st
            .props
            .iter()
            .copied()
            .filter(|&(s, _)| !ix.roles.sub(r, s))
            .collect();
        if !props.is_empty() {
            let Some(x) = ds_admit(st, out) else { return };
            for (s, c) in props {
                let Some(id) = prop_id(x, s, c, out) else {
                    return;
                };
                out.send(e, Concl::PredC(me, id));
            }
        }
    }
    // The Back handler has already inserted this link.
    if dx.counting
        && dx.root.is_some()
        && matches!(st.back.as_slice(), [(_, srcs)] if srcs.list.as_slice() == [e])
        && dl(st).is_none_or(|d| d.dpreds.is_empty())
    {
        replay_counting_predecessor(ix, st, out);
    }
    let Some(x) = st.extra.as_mut().and_then(|x| x.dl.as_deref_mut()) else {
        return;
    };
    let skip_late = out.dl().shared_facts && skip_non_root_late_predc();
    let forward = out.dl().forwards_facts() && !dix(ix).is_root(e);
    for k in 0..x.store.preds.len() {
        let i = x.store.preds[k];
        if skip_late && x.store.clauses[i as usize].fact {
            continue;
        }
        if let Some(cid) = pred_id(x, i, out)
            && meets(ix, &x.store.clauses[i as usize].c, r)
        {
            out.send(
                e,
                pred_msg(me, cid, forward && x.store.clauses[i as usize].fact),
            );
        }
    }
}

/// A marker `a → a`: the atom may hold of the context's instance.
pub fn hyp<S: Sink>(st: &mut State, a: Ex, out: &mut S) -> bool {
    if st.bottom || a == TOP || st.subs.contains(&a) {
        return false;
    }
    let Some(x) = ds_admit(st, out) else {
        return false;
    };
    match set_insert_admit(&mut x.hyps, a, out) {
        Some(true) => {}
        Some(false) => return false,
        None => {
            x.store.interrupted = true;
            return false;
        }
    }
    let _ = x
        .store
        .add_admitted(Clause::new(vec![Lit::x(a)], vec![Lit::x(a)]), out);
    true
}

/// A predecessor registers by its existential restriction e: it takes the clauses over the
/// predecessor that e's role meets, the propagations, and unsatisfiability.
pub fn dedge<S: Sink>(ix: &Index, me: Ex, st: &mut State, u: Ex, e: Ex, out: &mut S) -> bool {
    let dx = dix(ix);
    let bottom = st.bottom;
    let first = dx.counting && dx.root.is_some() && !has_predecessor(st);
    let props: Vec<(Role, Ex)> = st.props.to_vec();
    // a predecessor of a rooted run may reach the context over f_e(u) and finds the role
    // premises itself, with every role over f_e(u)
    let any = dx.counting || dx.root.is_some();
    if tracing() {
        eprintln!(
            "TR REG {} me={me} hyp={:?} u={u} e={e}",
            tr_ctx(st, false),
            dix(ix).of_hyp.get(&me)
        );
    }
    let Some(x) = ds_admit(st, out) else {
        return false;
    };
    x.empty_core = dix(ix).of_hyp.contains_key(&me);
    if x.dpreds.contains(&(u, e)) {
        return false;
    }
    if !vec_push_admit(&mut x.dpreds, (u, e), out) {
        x.store.interrupted = true;
        return false;
    }
    if bottom {
        let Some(id) = DlRun::empty_admitted(out) else {
            x.store.interrupted = true;
            return false;
        };
        out.send(u, Concl::PredC(me, id));
        return true;
    }
    let Some(r) = role_of(ix, e) else { return true };
    let to_root = (dix(ix).is_root(u) || skip_non_root_late_predc()) && out.dl().shared_facts;
    let forward = out.dl().forwards_facts() && !dix(ix).is_root(u);
    for k in 0..x.store.preds.len() {
        let i = x.store.preds[k];
        if to_root && x.store.clauses[i as usize].fact {
            continue;
        }
        if let Some(cid) = pred_id(x, i, out)
            && (any || meets(ix, &x.store.clauses[i as usize].c, r))
        {
            out.send(
                u,
                pred_msg(me, cid, forward && x.store.clauses[i as usize].fact),
            );
        }
    }
    for (s, c) in props {
        if any || ix.roles.sub(r, s) {
            let Some(id) = prop_id(x, s, c, out) else {
                break;
            };
            out.send(u, Concl::PredC(me, id));
        }
    }
    if first {
        replay_counting_predecessor(ix, st, out);
    }
    true
}

/// Visits each existential restriction of this context whose successor is `v` in
/// ascending restriction-ID order without duplicates and without allocating an
/// intermediate edge snapshot, stopping early when `cb` returns `false`.
fn for_each_reaching(dx: &DlIx, st: &State, v: Ex, mut cb: impl FnMut(Ex) -> bool) -> bool {
    reaching::<false>(dx, st, v, 0, |e| e.is_none_or(&mut cb))
}

/// [`for_each_reaching`], which also calls `cb(None)` after every `every` candidate
/// entries that the scan reads, from the context's explicit edges and from `by_succ[v]`,
/// whether they match or not, so that a long scan checks the run's bounds however much or
/// little each visit does, and stops when that call returns `false` (item 1396).
fn for_each_reaching_polled(
    dx: &DlIx,
    st: &State,
    v: Ex,
    every: usize,
    cb: impl FnMut(Option<Ex>) -> bool,
) -> bool {
    reaching::<true>(dx, st, v, every.max(1), cb)
}

/// The scan of [`for_each_reaching`] and [`for_each_reaching_polled`]. Without `POLL` the
/// count of the entries read is compiled out and `cb` never sees `None`, so a run that
/// does not count scans as it did before item 1396.
#[inline(always)]
fn reaching<const POLL: bool>(
    dx: &DlIx,
    st: &State,
    v: Ex,
    every: usize,
    mut cb: impl FnMut(Option<Ex>) -> bool,
) -> bool {
    let mut read = 0usize;
    // counts `n` entries read and checks the bounds once `every` have been
    macro_rules! tick {
        ($n:expr) => {
            if POLL {
                read += $n;
                if read >= every {
                    read = 0;
                    if !cb(None) {
                        return false;
                    }
                }
            }
        };
    }
    let explicit = dl(st).map_or(&[][..], |x| x.edges_to(v));
    if dx.of_hyp.contains_key(&v) {
        for &(e, _) in explicit {
            if !cb(Some(e)) {
                return false;
            }
            tick!(1);
        }
        return true;
    }
    // strictly ascending, as `DlIx::new` asserts when it builds the lists
    let unit_candidates = dx.by_succ.get(&v).map_or(&[][..], Vec::as_slice);
    let mut ei = 0usize;
    let mut ui = 0usize;
    loop {
        while ui < unit_candidates.len() && !st.subs.contains(&unit_candidates[ui]) {
            ui += 1;
            tick!(1);
        }
        let (next, n) = match (
            explicit.get(ei).map(|&(e, _)| e),
            unit_candidates.get(ui).copied(),
        ) {
            (Some(ee), Some(ue)) => match ee.cmp(&ue) {
                std::cmp::Ordering::Less => {
                    ei += 1;
                    (ee, 1)
                }
                std::cmp::Ordering::Greater => {
                    ui += 1;
                    (ue, 1)
                }
                std::cmp::Ordering::Equal => {
                    ei += 1;
                    ui += 1;
                    (ee, 2)
                }
            },
            (Some(ee), None) => {
                ei += 1;
                (ee, 1)
            }
            (None, Some(ue)) => {
                ui += 1;
                (ue, 1)
            }
            (None, None) => return true,
        };
        if !cb(Some(next)) {
            return false;
        }
        // one entry at a time, so that a duplicate read from both streams cannot carry
        // the count past `every`
        for _ in 0..n {
            tick!(1);
        }
    }
}

/// The candidate entries [`for_each_reaching`] reads for the successor `v`, at most: the
/// context's explicit edges to `v` and, unless `v` is hypothetical, the restrictions whose
/// successor is `v`. A scan that stops early reads fewer.
fn reaching_reads(dx: &DlIx, st: &State, v: Ex) -> usize {
    let explicit = dl(st).map_or(0, |x| x.edges_to(v).len());
    if dx.of_hyp.contains_key(&v) {
        explicit
    } else {
        explicit + dx.by_succ.get(&v).map_or(0, Vec::len)
    }
}

/// Charges the candidate entries that Pred reads for the successor `v` to the bound on
/// derived conclusions, [`WORK_READS`] entries to a conclusion, with the context's
/// remainder carried across calls (item 1396). A run that counts can send each predecessor so many clauses
/// over it that Pred reads millions of restrictions and derives nothing from them, which
/// the bound would otherwise not see: ore_ont_14817 of the ORE 2015 DL sample read 35
/// million on one thread in 4.6 s before its first thousand conclusions. The count of an
/// activation's reads depends on its premises alone, so a run in steps still passes or
/// keeps its bound in the same way on every schedule.
fn charge_reaching_reads<S: Sink>(dx: &DlIx, st: &mut State, v: Ex, out: &mut S) {
    let reads = reaching_reads(dx, st, v);
    charge_pred_reads(st, reads, out);
}

fn charge_pred_reads<S: Sink>(st: &mut State, reads: usize, out: &mut S) {
    let Some(x) = st.extra.as_mut().and_then(|e| e.dl.as_deref_mut()) else {
        return;
    };
    let rem = x.scan_reads as usize + reads;
    x.scan_reads = (rem % WORK_READS) as u8;
    if rem >= WORK_READS {
        out.worked(rem / WORK_READS);
    }
}

/// A new maximal literal replays the clauses from its successor. Even
/// when no role matches, each candidate costs a clause lookup. Charge
/// this direction of Pred too in the non-counting attempt.
fn charge_pred_replay(st: &mut State, v: Ex, out: &mut impl Sink) -> bool {
    let reads = dl(st).and_then(|x| x.pred_in.get(&v)).map_or(0, Vec::len);
    if reads == 0 {
        return true;
    }
    charge_pred_reads(st, reads, out);
    out.go_on()
}

/// A clause over the predecessor from the successor `v`, in the context `me`: Pred with
/// each existential restriction that reaches v over `f_e(x)`, and in a rooted run along
/// each of the context's edges over `f_e(u)` to v, once per clause.
pub fn pred_c<S: Sink>(ix: &Index, me: Ex, st: &mut State, v: Ex, cid: u32, out: &mut S) -> bool {
    if st.bottom {
        return false;
    }
    let dx = dix(ix);
    let root = dx.is_root(me);
    let Some(x) = ds_admit(st, out) else {
        return false;
    };
    if x.pred_seen.contains(&(v, cid)) {
        return false;
    }
    let (is_const_shared, is_mark) = {
        let c = out.dl().table.get(cid);
        let cs =
            dx.root.is_some() && out.dl().shared_facts && constants_only(ix, dx, &out.dl().lits, c);
        (cs, cs && super::dl_root::is_marker(c))
    };
    let pairs_nonempty = x.root.as_deref().is_some_and(|r| !r.edges_to(v).is_empty());
    // only a shared ground clause that is no marker asks whether an ordinary edge reaches
    // v, and only when no rooted pair does
    let has_ord = is_const_shared
        && !is_mark
        && !pairs_nonempty
        && !root
        && match eligible_ordinary_edge_metered(ix, dx, st, v, out) {
            Some(has) => has,
            None => {
                mark_interrupted(st);
                return false;
            }
        };
    let x = ds(st);
    let has_edge = pairs_nonempty || has_ord;
    let queue_pending = is_const_shared && !has_edge && !is_mark;
    if queue_pending && super::dl_root::root_admit(x, out).is_none() {
        x.store.interrupted = true;
        return false;
    }
    let Some(bound) = set_insert_bound(&x.pred_seen, &(v, cid))
        .and_then(|a| map_vec_push_bound(&x.pred_in, &v).and_then(|b| a.checked_add(b)))
        .and_then(|ab| {
            if queue_pending {
                let r = x.root.as_deref().expect("root_admit initialized RootSt");
                map_vec_push_bound(&r.pred_pending, &v).and_then(|p| ab.checked_add(p))
            } else {
                Some(ab)
            }
        })
    else {
        out.speculative_overflow();
        x.store.interrupted = true;
        return false;
    };
    if bound > 0 && !out.admit_dl(bound) {
        x.store.interrupted = true;
        return false;
    }
    let mut delta = set_insert_delta(&mut x.pred_seen, (v, cid)).unwrap_or(0);
    delta += map_vec_push(&mut x.pred_in, v, cid);
    if queue_pending {
        let r = x
            .root
            .as_deref_mut()
            .expect("root_admit initialized RootSt");
        delta += map_vec_push(&mut r.pred_pending, v, cid);
    }
    if bound > 0 {
        out.commit_dl(bound, delta);
    }
    if !root && virt_univ_enabled(dx, out) && !virt_record_demand(st, v, cid, out) {
        mark_interrupted(st);
        return true;
    }
    let mut found_guard = Guard::new(out);
    let mut found = Found {
        root,
        ..Found::default()
    };
    let mut ok = true;
    if is_const_shared {
        if has_edge && !is_mark {
            found.rule = "predg";
            let bytes = {
                let c = found_guard.dl().table.get(cid);
                side_exact_bytes(c.body().len(), c.head().len())
            };
            let Some(bytes) = bytes else {
                found_guard.speculative_overflow();
                mark_interrupted(st);
                return true;
            };
            if !found.reserve_one_admitted(1, bytes, &mut found_guard) {
                mark_interrupted(st);
                return true;
            }
            let side = {
                let c = found_guard.dl().table.get(cid);
                (c.body().to_vec(), c.head().to_vec())
            };
            found.push(side);
            found_guard.release_to(found.held_bytes());
        }
    } else {
        if !root {
            let has_virt_holders = virt_univ_enabled(dx, &found_guard)
                && dl(st)
                    .and_then(|x| x.virt.as_deref())
                    .is_some_and(|vu| !vu.holders.is_empty());
            if dx.counting || has_virt_holders {
                // a run that counts (or has active virtual universal holders) charges the
                // scan before it starts and checks its bounds, and the scan checks them
                // again as it passes over candidates
                charge_reaching_reads(dx, st, v, &mut found_guard);
                if !found_guard.go_on() {
                    mark_interrupted(st);
                    return true;
                }
                ok = for_each_reaching_polled(dx, st, v, PRODUCT_POLL, |e| match e {
                    None => found_guard.go_on(),
                    Some(e) => {
                        into_nominal(ix, e).is_some()
                            || pred(ix, st, e, cid, None, &mut found, &mut found_guard)
                    }
                });
            } else {
                ok = for_each_reaching(dx, st, v, |e| {
                    into_nominal(ix, e).is_some()
                        || pred(ix, st, e, cid, None, &mut found, &mut found_guard)
                });
            }
        }
        if ok
            && let Some(pairs) = dl(st)
                .and_then(|x| x.root.as_deref())
                .map(|r| r.edges_to(v))
        {
            for &(e, u) in pairs {
                if !super::dl_root::root_pred(ix, st, e, u, cid, None, &mut found, &mut found_guard)
                {
                    ok = false;
                    break;
                }
            }
        }
    }
    if !ok {
        mark_interrupted(st);
        return true;
    }
    if root {
        drain_with_admitted(ix, st, found, &mut found_guard, &RootDerive);
    } else {
        drain_admitted(ix, st, found, &mut found_guard);
    }
    true
}

/// Pred over the successor term f with the clause `cid` of f's successor: each body atom `A`
/// takes a premise whose maximal literal is `F(f, A)`, each role atom `s(y, x)` one whose
/// maximal literal is a role below s over f(x), and the head's literals over y become
/// literals over x and f(x). `fixed` is the premise that a new clause gives for one of
/// these literals, which the inference must use at one of the places it fits. Counts
/// borrowed premises with zero heap allocation and pre-admits `Found::prods` growth,
/// payload, and `prune` scratch before materializing any lists or interning head literals.
fn pred<S: Sink>(
    ix: &Index,
    st: &State,
    f: Ex,
    cid: u32,
    fixed: Option<(Lit, &Side)>,
    found: &mut Found,
    guard: &mut Guard<'_, S>,
) -> bool {
    use super::dl_clause::XLit;
    use std::mem::size_of;

    found.rule = "pred";
    let dx = dix(ix);
    let inv = |r: Role| dx.inv(ix, r);
    let map_xl = |lits: &Lits, l: Lit| -> Result<Option<XLit>, ()> {
        let v = lits.view(l, inv);
        if is_ground(v) {
            return Ok(None);
        }
        // a role atom between x and a constant goes only to the root
        if let XLit::Role(_, a, b) = v
            && matches!((a, b), (RTerm::X, RTerm::C(_)) | (RTerm::C(_), RTerm::X))
        {
            return Err(());
        }
        let t = |t: RTerm| match t {
            RTerm::Y => Some(RTerm::X),
            RTerm::X => Some(RTerm::Fx(f)),
            RTerm::C(_) => Some(t),
            _ => None,
        };
        let w = match v {
            XLit::Atom(a, b) => t(b).map(|b| XLit::Atom(a, b)),
            XLit::Role(r, a, b) => t(a).zip(t(b)).map(|(a, b)| XLit::Role(r, a, b)),
            XLit::Eq(a, b) => t(a).zip(t(b)).map(|(a, b)| XLit::Eq(a, b)),
            XLit::Ne(a, b) => t(a).zip(t(b)).map(|(a, b)| XLit::Ne(a, b)),
        };
        match w {
            None => Err(()),
            Some(XLit::Eq(a, b)) if a == b => Err(()),
            Some(w) => Ok(Some(w)),
        }
    };
    let fits = |n: Lit, p: Lit| match n.kind() {
        RL if dx.counting => p.kind() == RL && p.fun() == f && dx.sub(ix, p.atom(), n.atom()),
        _ => n == p,
    };
    // In a run without the root, `x ≈ y` is the one general literal of a head, which the
    // at-most rule makes when x is its own neighbour (item 1450), and it reaches the
    // predecessor as `f(x) ≈ x`.
    let xy = |lits: &Lits, l: Lit| {
        dx.root.is_none()
            && matches!(
                lits.view(l, inv),
                XLit::Eq(RTerm::X, RTerm::Y) | XLit::Eq(RTerm::Y, RTerm::X)
            )
    };

    // Pass 0 (zero allocations): validate clause, count `ground_len`, `head_len`, `need_len`,
    // and check whether `fixed` fits at least one body place.
    let virt = virt_univ_enabled(dx, guard) && dx.virt_univ_fun_safe(ix, f);
    let (ground_len, head_len, need_len, single_ry, c_body_len, c_head_len, first_fit_k) = if virt {
        let pass0_meter = Meter::new(Bill::Work);
        let (c_body_len, c_head_len) = {
            let c = guard.dl().table.get(cid);
            (c.body().len(), c.head().len())
        };
        let f_role = role_of(ix, f);
        let mut x_count = 0usize;
        let mut ry_count = 0usize;
        let mut first_fit_k = None;
        for bi in 0..c_body_len {
            if !pass0_meter.read_mut(1, guard) {
                let _ = finish_virt_meter(pass0_meter, guard);
                return false;
            }
            let l = guard.dl().table.get(cid).body()[bi];
            match l.kind() {
                X => {
                    if first_fit_k.is_none()
                        && let Some((p, _)) = fixed
                        && fits(Lit::f(f, l.atom()), p)
                    {
                        first_fit_k = Some(x_count);
                    }
                    x_count += 1;
                }
                RY => {
                    ry_count += 1;
                    if f_role.is_none_or(|r| !ix.roles.sub(r, l.atom())) {
                        return finish_virt_meter(pass0_meter, guard);
                    }
                }
                _ => {}
            }
        }
        let single_ry = if ry_count > 0 { f_role } else { None };
        if first_fit_k.is_none()
            && let Some((p, _)) = fixed
            && let Some(r) = single_ry
            && fits(Lit::rl(f, r), p)
        {
            first_fit_k = Some(x_count);
        }
        if fixed.is_some() && first_fit_k.is_none() {
            return finish_virt_meter(pass0_meter, guard);
        }
        let need_len = x_count + usize::from(single_ry.is_some());
        let mut head_len = 0usize;
        for hi in 0..c_head_len {
            if !pass0_meter.read_mut(1, guard) {
                let _ = finish_virt_meter(pass0_meter, guard);
                return false;
            }
            let (kind, is_xy) = {
                let dl = guard.dl();
                let l = dl.table.get(cid).head()[hi];
                (l.kind(), l.kind() == XL && xy(&dl.lits, l))
            };
            match kind {
                Y | RY => head_len += 1,
                XL if is_xy => head_len += 1,
                _ => return finish_virt_meter(pass0_meter, guard),
            }
        }
        if !finish_virt_meter(pass0_meter, guard) {
            return false;
        }
        (
            0usize,
            head_len,
            need_len,
            single_ry,
            c_body_len,
            c_head_len,
            first_fit_k,
        )
    } else {
        let dl = guard.dl();
        let lits = &dl.lits;
        let c = dl.table.get(cid);
        let mut ground_len = 0usize;
        let mut x_count = 0usize;
        let mut ry_count = 0usize;
        for &l in c.body() {
            match l.kind() {
                XL if dx.root.is_some() => {
                    if !is_ground(lits.view(l, inv)) {
                        return true;
                    }
                    ground_len += 1;
                }
                X => x_count += 1,
                RY => ry_count += 1,
                _ => {}
            }
        }
        let single_ry = if !dx.counting && ry_count > 0 {
            let Some(r) = role_of(ix, f) else {
                return true;
            };
            if !meets(ix, c, r) {
                return true;
            }
            Some(r)
        } else {
            None
        };
        let need_len = x_count
            + if dx.counting {
                ry_count
            } else {
                usize::from(single_ry.is_some())
            };
        let mut first_fit_k = None;
        if let Some((p, _)) = fixed {
            let mut idx = 0usize;
            for &l in c.body() {
                if l.kind() == X {
                    if fits(Lit::f(f, l.atom()), p) {
                        first_fit_k = Some(idx);
                        break;
                    }
                    idx += 1;
                }
            }
            if first_fit_k.is_none() {
                if dx.counting {
                    let mut idx = x_count;
                    for &l in c.body() {
                        if l.kind() == RY {
                            if fits(Lit::rl(f, l.atom()), p) {
                                first_fit_k = Some(idx);
                                break;
                            }
                            idx += 1;
                        }
                    }
                } else if let Some(r) = single_ry
                    && fits(Lit::rl(f, r), p)
                {
                    first_fit_k = Some(x_count);
                }
            }
            if first_fit_k.is_none() {
                return true;
            }
        }
        let mut head_len = 0usize;
        let head_meter = Meter::checks();
        for &l in c.head() {
            if dx.root.is_some() && !head_meter.read(1, &*guard) {
                return false;
            }
            match l.kind() {
                Y => {
                    if dx.root.is_some() {
                        let a = l.atom();
                        if head_x_holds(st, a) {
                            return true;
                        }
                        if let Some((_, side)) = fixed {
                            let Some(kept) =
                                head_x_kept_metered(ix, dx, st, a, &head_meter, &*guard)
                            else {
                                return false;
                            };
                            if kept && side.0.binary_search(&Lit::x(a)).is_ok() {
                                return true;
                            }
                        }
                    }
                    head_len += 1;
                }
                RY => {
                    if dx.root.is_some() && holds_succ(ix, dx, st, Lit::rl(f, l.atom())) {
                        return true;
                    }
                    head_len += 1;
                }
                XL if dx.root.is_some() => match map_xl(lits, l) {
                    Ok(None) if self::dl(st).is_some_and(|x| x.store.holds_unit(l, false)) => {
                        return true;
                    }
                    Ok(None) => head_len += 1,
                    Ok(Some(XLit::Ne(a, b))) if a == b => {}
                    Ok(Some(_)) => head_len += 1,
                    Err(()) => return true,
                },
                XL if xy(lits, l) => head_len += 1,
                _ => return true,
            }
        }
        (
            ground_len,
            head_len,
            need_len,
            single_ry,
            c.body().len(),
            c.head().len(),
            first_fit_k,
        )
    };

    let Some(base_bytes) = side_exact_bytes(ground_len, head_len) else {
        guard.speculative_overflow();
        return false;
    };
    let meter = Meter::checks();
    let partner_taut = |c: &Clause, pb: &[Lit], out: &Guard<'_, S>| -> Option<bool> {
        if dx.root.is_none() || pb.is_empty() {
            return Some(false);
        }
        let mut stopped = false;
        let no_taut = meter.scan(c.head(), out, |&hl| {
            if hl.kind() != Y {
                return true;
            }
            match head_x_kept_metered(ix, dx, st, hl.atom(), &meter, out) {
                Some(true) => pb.binary_search(&Lit::x(hl.atom())).is_err(),
                Some(false) => true,
                None => {
                    stopped = true;
                    false
                }
            }
        })?;
        if stopped { None } else { Some(!no_taut) }
    };
    let for_each_need = |c: &Clause, cb: &mut dyn FnMut(usize, Lit) -> bool| {
        let mut idx = 0usize;
        for &l in c.body() {
            if l.kind() == X {
                if !cb(idx, Lit::f(f, l.atom())) {
                    return;
                }
                idx += 1;
            }
        }
        if dx.counting {
            for &l in c.body() {
                if l.kind() == RY {
                    if !cb(idx, Lit::rl(f, l.atom())) {
                        return;
                    }
                    idx += 1;
                }
            }
        } else if let Some(r) = single_ry {
            let _ = cb(idx, Lit::rl(f, r));
        }
    };

    let empty_side = unit();
    let emit_place = |fixed_place: Option<(usize, &Side)>,
                      found: &mut Found,
                      guard: &mut Guard<'_, S>|
     -> bool {
        let virt_meter = Meter::new(Bill::Work);
        // Pred usually has only a few needs. Keep their counts from the admission
        // pass so exact-capacity allocation need not walk their postings again.
        let mut counts = [0; 8];
        // Pass 1 (zero allocations): count borrowed partner premises and exact bytes.
        let (prod_bytes, prune_scratch, empty_pos) = {
            let Some(mut lists_bytes) = need_len.checked_mul(size_of::<Vec<Side>>()) else {
                guard.speculative_overflow();
                return false;
            };
            let mut max_list_len = 0usize;
            let mut empty_pos = false;
            let mut overflow = false;
            let mut stopped = false;
            if virt {
                if !for_each_virt_need_metered(
                    cid,
                    c_body_len,
                    f,
                    single_ry,
                    &virt_meter,
                    guard,
                    |j, n, guard| {
                        let mut count = 0usize;
                        let mut sides_bytes = 0usize;
                        if let Some((k, side)) = fixed_place
                            && j == k
                        {
                            count = 1;
                            let Some(b) = side_exact_bytes(side.0.len(), side.1.len()) else {
                                overflow = true;
                                return false;
                            };
                            sides_bytes = b;
                        } else {
                            let mut acc = |b1: &[Lit],
                                           b2: &[Lit],
                                           ph: &[Lit],
                                           without: Option<Lit>,
                                           _: bool|
                             -> bool {
                                let Some(sb) = side_two_body_bytes(b1, b2, ph, without, None)
                                    .and_then(|b| sides_bytes.checked_add(b))
                                else {
                                    overflow = true;
                                    return false;
                                };
                                let Some(nc) = count.checked_add(1) else {
                                    overflow = true;
                                    return false;
                                };
                                count = nc;
                                sides_bytes = sb;
                                true
                            };
                            if !for_each_partner_succ_virt_metered(
                                ix,
                                dx,
                                st,
                                n,
                                &virt_meter,
                                guard,
                                &mut acc,
                            ) && !overflow
                            {
                                stopped = true;
                                return false;
                            }
                            if overflow || stopped {
                                return false;
                            }
                        }
                        if count == 0 {
                            empty_pos = true;
                            return false;
                        }
                        if let Some(saved) = counts.get_mut(j) {
                            *saved = count;
                        }
                        max_list_len = max_list_len.max(count);
                        let Some(pos_bytes) = count
                            .checked_mul(size_of::<Side>())
                            .and_then(|b| b.checked_add(sides_bytes))
                            .and_then(|b| lists_bytes.checked_add(b))
                        else {
                            overflow = true;
                            return false;
                        };
                        lists_bytes = pos_bytes;
                        true
                    },
                ) {
                    stopped = true;
                }
            } else {
                let c = guard.dl().table.get(cid);
                for_each_need(c, &mut |j, n| {
                    let mut count = 0usize;
                    let mut sides_bytes = 0usize;
                    if let Some((k, side)) = fixed_place
                        && j == k
                    {
                        count = 1;
                        let Some(b) = side_exact_bytes(side.0.len(), side.1.len()) else {
                            overflow = true;
                            return false;
                        };
                        sides_bytes = b;
                    } else {
                        let mut acc = |pb: &[Lit], ph: &[Lit], without: Option<Lit>| -> bool {
                            if dx.root.is_some() {
                                match partner_taut(c, pb, &*guard) {
                                    Some(true) => return true,
                                    Some(false) => {}
                                    None => {
                                        stopped = true;
                                        return false;
                                    }
                                }
                            }
                            let Some(sb) = side_parts_bytes(&empty_side, pb, ph, without, None)
                                .and_then(|b| sides_bytes.checked_add(b))
                            else {
                                overflow = true;
                                return false;
                            };
                            let Some(nc) = count.checked_add(1) else {
                                overflow = true;
                                return false;
                            };
                            count = nc;
                            sides_bytes = sb;
                            true
                        };
                        if dx.root.is_some() {
                            match n.kind() {
                                RL if dx.counting => {
                                    for_each_partner_rl_metered(
                                        ix,
                                        st,
                                        f,
                                        n.atom(),
                                        &meter,
                                        &*guard,
                                        &mut acc,
                                    );
                                }
                                _ => {
                                    for_each_partner_succ_metered(
                                        ix, dx, st, n, &meter, &*guard, &mut acc,
                                    );
                                }
                            }
                            if meter.stopped() {
                                stopped = true;
                            }
                        } else {
                            match n.kind() {
                                RL if dx.counting => {
                                    for_each_partner_rl(ix, dx, st, f, n.atom(), &mut acc);
                                }
                                _ => {
                                    for_each_partner_succ(ix, dx, st, n, &mut acc);
                                }
                            }
                        }
                        if overflow || stopped {
                            return false;
                        }
                    }
                    if count == 0 {
                        empty_pos = true;
                        return false;
                    }
                    if let Some(saved) = counts.get_mut(j) {
                        *saved = count;
                    }
                    max_list_len = max_list_len.max(count);
                    let Some(pos_bytes) = count
                        .checked_mul(size_of::<Side>())
                        .and_then(|b| b.checked_add(sides_bytes))
                        .and_then(|b| lists_bytes.checked_add(b))
                    else {
                        overflow = true;
                        return false;
                    };
                    lists_bytes = pos_bytes;
                    true
                });
            }
            if stopped {
                if virt {
                    let _ = finish_virt_meter(virt_meter, guard);
                }
                return false;
            }
            if overflow {
                if virt {
                    let _ = finish_virt_meter(virt_meter, guard);
                }
                guard.speculative_overflow();
                return false;
            }
            if empty_pos {
                (0, 0, true)
            } else {
                let Some(prod_bytes) = lists_bytes.checked_add(base_bytes) else {
                    if virt {
                        let _ = finish_virt_meter(virt_meter, guard);
                    }
                    guard.speculative_overflow();
                    return false;
                };
                let prune_scratch = if max_list_len < 2 {
                    0
                } else {
                    let Some(ps) = max_list_len.checked_mul(PRUNE_SCRATCH_ELEM) else {
                        if virt {
                            let _ = finish_virt_meter(virt_meter, guard);
                        }
                        guard.speculative_overflow();
                        return false;
                    };
                    ps
                };
                (prod_bytes, prune_scratch, false)
            }
        };
        if empty_pos {
            return !virt || finish_virt_meter(virt_meter, guard);
        }
        if !found.reserve_prod_admitted(prod_bytes, prune_scratch, 0, guard) {
            if virt {
                let _ = finish_virt_meter(virt_meter, guard);
            }
            return false;
        }
        // Pass 2 (post-admission): build exact-capacity `(ground, head)` and `lists`.
        let mut ground = Vec::with_capacity(ground_len);
        let mut head = Vec::with_capacity(head_len);
        {
            let c = guard.dl().table.get(cid);
            if dx.root.is_some() {
                for &l in c.body() {
                    if l.kind() == XL {
                        ground.push(l);
                    }
                }
            }
            for &l in c.head() {
                match l.kind() {
                    Y => head.push(Lit::x(l.atom())),
                    RY => head.push(Lit::rl(f, l.atom())),
                    XL if dx.root.is_none() => {
                        if let Made::Lit(m) = Lit::eq(Term::Fun(f), Term::X) {
                            head.push(m);
                        }
                    }
                    _ => {}
                }
            }
        }
        if dx.root.is_some() {
            for idx in 0..c_head_len {
                let step = {
                    let dl = guard.dl();
                    let l = dl.table.get(cid).head()[idx];
                    if l.kind() != XL {
                        None
                    } else {
                        Some((l, map_xl(&dl.lits, l).expect("validated in pass 0")))
                    }
                };
                if let Some((l, mapped)) = step {
                    match mapped {
                        None => head.push(l),
                        Some(w) => {
                            let Some(made) =
                                super::dl_clause::admit_lit(diagonal_literal(ix, w), inv, guard)
                            else {
                                drop(ground);
                                drop(head);
                                guard.release_to(found.held_bytes());
                                return false;
                            };
                            if let Made::Lit(m) = made {
                                head.push(m);
                            }
                        }
                    }
                }
            }
        }
        let mut lists = Vec::with_capacity(need_len);
        let mut stopped = false;
        if virt {
            if !for_each_virt_need_metered(
                cid,
                c_body_len,
                f,
                single_ry,
                &virt_meter,
                guard,
                |j, n, guard| {
                    if let Some((k, side)) = fixed_place
                        && j == k
                    {
                        lists.push(vec![(side.0.clone(), side.1.clone())]);
                        return true;
                    }
                    let count = counts.get(j).copied().unwrap_or_else(|| {
                        let mut count = 0usize;
                        if !for_each_partner_succ_virt_metered(
                            ix,
                            dx,
                            st,
                            n,
                            &virt_meter,
                            guard,
                            |_, _, _, _, _| {
                                count += 1;
                                true
                            },
                        ) {
                            stopped = true;
                        }
                        count
                    });
                    if stopped {
                        return false;
                    }
                    let mut v = Vec::with_capacity(count);
                    let mut virt_hits = 0usize;
                    if !for_each_partner_succ_virt_metered(
                        ix,
                        dx,
                        st,
                        n,
                        &virt_meter,
                        guard,
                        |b1, b2, ph, without, is_virt| {
                            if is_virt {
                                virt_hits += 1;
                            }
                            v.push(merge_two_body(b1, b2, ph, without, None));
                            true
                        },
                    ) {
                        stopped = true;
                        return false;
                    }
                    if virt_hits > 0 {
                        guard
                            .dl()
                            .virt_stats
                            .demanded_joins
                            .fetch_add(virt_hits, Ordering::Relaxed);
                    }
                    lists.push(v);
                    true
                },
            ) {
                stopped = true;
            }
        } else {
            let c = guard.dl().table.get(cid);
            for_each_need(c, &mut |j, n| {
                if let Some((k, side)) = fixed_place
                    && j == k
                {
                    lists.push(vec![(side.0.clone(), side.1.clone())]);
                } else {
                    let count = counts.get(j).copied().unwrap_or_else(|| {
                        let mut count = 0usize;
                        let mut count_cb = |pb: &[Lit], _: &[Lit], _: Option<Lit>| {
                            if dx.root.is_some() {
                                match partner_taut(c, pb, &*guard) {
                                    Some(true) => return true,
                                    Some(false) => {}
                                    None => {
                                        stopped = true;
                                        return false;
                                    }
                                }
                            }
                            count += 1;
                            true
                        };
                        if dx.root.is_some() {
                            match n.kind() {
                                RL if dx.counting => {
                                    for_each_partner_rl_metered(
                                        ix,
                                        st,
                                        f,
                                        n.atom(),
                                        &meter,
                                        &*guard,
                                        &mut count_cb,
                                    );
                                }
                                _ => {
                                    for_each_partner_succ_metered(
                                        ix,
                                        dx,
                                        st,
                                        n,
                                        &meter,
                                        &*guard,
                                        &mut count_cb,
                                    );
                                }
                            }
                            if meter.stopped() {
                                stopped = true;
                            }
                        } else {
                            match n.kind() {
                                RL if dx.counting => {
                                    for_each_partner_rl(ix, dx, st, f, n.atom(), &mut count_cb);
                                }
                                _ => {
                                    for_each_partner_succ(ix, dx, st, n, &mut count_cb);
                                }
                            }
                        }
                        count
                    });
                    if stopped {
                        return false;
                    }
                    let mut v = Vec::with_capacity(count);
                    let mut push_cb = |pb: &[Lit], ph: &[Lit], without: Option<Lit>| {
                        if dx.root.is_some() {
                            match partner_taut(c, pb, &*guard) {
                                Some(true) => return true,
                                Some(false) => {}
                                None => {
                                    stopped = true;
                                    return false;
                                }
                            }
                        }
                        v.push(merge_parts(&empty_side, pb, ph, without, None));
                        true
                    };
                    if dx.root.is_some() {
                        match n.kind() {
                            RL if dx.counting => {
                                for_each_partner_rl_metered(
                                    ix,
                                    st,
                                    f,
                                    n.atom(),
                                    &meter,
                                    &*guard,
                                    &mut push_cb,
                                );
                            }
                            _ => {
                                for_each_partner_succ_metered(
                                    ix,
                                    dx,
                                    st,
                                    n,
                                    &meter,
                                    &*guard,
                                    &mut push_cb,
                                );
                            }
                        }
                        if meter.stopped() {
                            stopped = true;
                        }
                    } else {
                        match n.kind() {
                            RL if dx.counting => {
                                for_each_partner_rl(ix, dx, st, f, n.atom(), &mut push_cb);
                            }
                            _ => {
                                for_each_partner_succ(ix, dx, st, n, &mut push_cb);
                            }
                        }
                    }
                    if stopped {
                        return false;
                    }
                    lists.push(v);
                }
                true
            });
        }
        if stopped {
            drop(lists);
            drop(ground);
            drop(head);
            guard.release_to(found.held_bytes());
            if virt {
                let _ = finish_virt_meter(virt_meter, guard);
            }
            return false;
        }
        let base = (ground, head);
        debug_assert_eq!(
            prod_inner_bytes(lists.capacity(), &lists, &base),
            prod_bytes
        );
        found.products(lists, base);
        guard.release_to(found.held_bytes());
        !virt || finish_virt_meter(virt_meter, guard)
    };

    match fixed {
        None => emit_place(None, found, guard),
        Some((_, side)) if !dx.counting || virt => emit_place(
            Some((first_fit_k.expect("validated in pass 0"), side)),
            found,
            guard,
        ),
        Some((p, side)) => {
            for k in 0..need_len {
                let mut matches_k = false;
                {
                    let c = guard.dl().table.get(cid);
                    for_each_need(c, &mut |j, n| {
                        if j == k {
                            matches_k = fits(n, p);
                            return false;
                        }
                        true
                    });
                }
                if !matches_k {
                    continue;
                }
                if !emit_place(Some((k, side)), found, guard) {
                    return false;
                }
            }
            true
        }
    }
}

/// Runs the rules on up to `budget` clauses waiting in the store, and stops early once
/// they gave the context units, which the EL rules take first. The answer is the number
/// of clauses processed.
pub fn flush<S: Sink>(ix: &Index, me: Ex, st: &mut State, out: &mut S, budget: usize) -> usize {
    let mut n = 0;
    // the minimums that waited for the units make their witnesses now, unless the context
    // holds a minimum that entails them
    let waiting = st
        .extra
        .as_mut()
        .and_then(|x| x.dl.as_deref_mut())
        .map(|x| std::mem::take(&mut x.pending))
        .unwrap_or_default();
    for d in waiting {
        if blocked(dix(ix), st, d) {
            continue;
        }
        if let Some(&w) = dix(ix).witnesses.get(&d) {
            out.me(Concl::Sub(w));
            n += 1;
        }
    }
    if n > 0 {
        return n;
    }
    let mut max_guard = Guard::new(out);
    let mut max: Vec<Lit> = Vec::new();
    while n < budget {
        if st.bottom {
            break;
        }
        match drain_virt_replay_step(ix, st, &mut max_guard) {
            ReplayStep::Empty => {}
            ReplayStep::Skipped => {
                if max_guard.stopped() {
                    mark_interrupted(st);
                    break;
                }
                continue;
            }
            ReplayStep::Progressed => {
                n += 1;
                if max_guard.busy() || max_guard.stopped() || max_guard.pause() {
                    break;
                }
                continue;
            }
            ReplayStep::Stopped => break,
        }
        let Some(x) = st.extra.as_mut().and_then(|x| x.dl.as_deref_mut()) else {
            break;
        };
        let dx = dix(ix);
        let rooted = dx.root.is_some();
        let Some(id) = x.store.peek_live(max_guard.dl()) else {
            break;
        };
        let Some((views_bytes, max_realloc)) =
            x.store.next_scratch_bound(id, rooted, &max, max.capacity())
        else {
            max_guard.speculative_overflow();
            x.store.interrupted = true;
            break;
        };
        let max_live = max.capacity() * std::mem::size_of::<Lit>();
        let Some(scratch_peak) = max_live
            .checked_add(max_realloc)
            .and_then(|b| b.checked_add(views_bytes))
        else {
            max_guard.speculative_overflow();
            x.store.interrupted = true;
            break;
        };
        if !max_guard.ensure_admitted(scratch_peak) {
            x.store.interrupted = true;
            break;
        }
        if rooted {
            let inv = |r: Role| dx.inv(ix, r);
            let ground_total = super::dl_clause::ground_total();
            let total_named = named_total_order(ix, me);
            let bound = {
                let o = super::dl_clause::Rooted {
                    ix,
                    lits: &max_guard.dl().lits,
                    inv: &inv,
                    ground_total,
                    total_named,
                };
                if query_of(ix, me).is_some() {
                    x.store.next_prepare_stage_id(&o, true, id, &mut max)
                } else {
                    x.store
                        .next_prepare_id(ix, Some(&o), id, &mut max, &max_guard.dl().lits)
                }
            };
            max_guard.release_to(max.capacity() * std::mem::size_of::<Lit>());
            let Some(bound) = bound else {
                max_guard.speculative_overflow();
                x.store.interrupted = true;
                break;
            };
            if !max_guard.admit_dl(bound) {
                x.store.interrupted = true;
                break;
            }
            let delta = {
                let o = super::dl_clause::Rooted {
                    ix,
                    lits: &max_guard.dl().lits,
                    inv: &inv,
                    ground_total,
                    total_named,
                };
                x.store.next_commit(ix, Some(&o), id, &max, max_guard.dl())
            };
            max_guard.commit_dl(bound, delta);
        } else {
            let bound = x
                .store
                .next_prepare_id(ix, None, id, &mut max, &max_guard.dl().lits);
            max_guard.release_to(max.capacity() * std::mem::size_of::<Lit>());
            let Some(bound) = bound else {
                max_guard.speculative_overflow();
                x.store.interrupted = true;
                break;
            };
            if !max_guard.admit_dl(bound) {
                x.store.interrupted = true;
                break;
            }
            let delta = x.store.next_commit(ix, None, id, &max, max_guard.dl());
            max_guard.commit_dl(bound, delta);
        }
        let mut given_fact = false;
        if rooted {
            super::dl_root::index_consts(ix, x, &max, id, &mut max_guard);
            if max_guard.stopped() {
                x.store.interrupted = true;
                break;
            }
            let inv = |r: Role| dx.inv(ix, r);
            x.empty_core = dx.of_hyp.contains_key(&me);
            let s = &mut x.store.clauses[id as usize];
            let (sel, gbody) = selection_flags(&max_guard.dl().lits, inv, &s.c);
            s.sel = sel;
            s.gbody = gbody;
            given_fact = max_guard.dl().shared_facts
                && s.fact
                && s.c.body().is_empty()
                && s.c.head().len() == 1;
            x.given_fact = given_fact;
        }
        let c_bytes = {
            let c = &x.store.clauses[id as usize].c;
            (c.body().len() + c.head().len()) * std::mem::size_of::<Lit>()
        };
        let Some(live_need) = (max.capacity() * std::mem::size_of::<Lit>()).checked_add(c_bytes)
        else {
            max_guard.speculative_overflow();
            x.given_fact = false;
            x.store.interrupted = true;
            break;
        };
        if !max_guard.ensure_admitted(live_need) {
            x.given_fact = false;
            x.store.interrupted = true;
            break;
        }
        n += 1;
        let c = x.store.clauses[id as usize].c.clone();
        if given_fact {
            super::dl_root::register_max(ix, me, st, &max, &mut max_guard);
            if max_guard.stopped() {
                if let Some(x) = st.extra.as_mut().and_then(|x| x.dl.as_deref_mut()) {
                    x.given_fact = false;
                    x.store.interrupted = true;
                }
                break;
            }
        }
        process(ix, me, st, id, &c, &max, &mut max_guard);
        drop(c);
        max_guard.release_to(max.capacity() * std::mem::size_of::<Lit>());
        if let Some(x) = st.extra.as_mut().and_then(|x| x.dl.as_deref_mut()) {
            x.given_fact = false;
        }
        // the units go to the EL rules first, and a stopped run leaves the rest queued,
        // as an activation of a run in steps does once it derived its share
        if max_guard.busy() || max_guard.stopped() || max_guard.pause() {
            break;
        }
    }
    n
}

/// The rules on one clause of the store, whose maximal literals are `max`.
fn process<S: Sink>(
    ix: &Index,
    me: Ex,
    st: &mut State,
    id: u32,
    c: &Clause,
    max: &[Lit],
    out: &mut S,
) {
    let roles = &ix.roles;
    let dx = dix(ix);
    // in a rooted run a clause can go to the predecessors and still have maximal literals
    let rooted = dx.root.is_some();
    // Declare `found_guard` strictly before `found` so LIFO drop always frees `found`
    // before releasing pre-admitted bytes, including on early return or panic unwind.
    let mut found_guard = Guard::new(out);
    let mut found = Found::default();
    if tracing() {
        let lits = &found_guard.dl().lits;
        eprintln!(
            "TR P {} {id} {} -> {}",
            tr_ctx(st, false),
            tr(ix, lits, c.body()),
            tr(ix, lits, c.head())
        );
    }
    if rooted {
        if !super::dl_root::join_body(ix, st, c, &mut found, &mut found_guard) {
            mark_interrupted(st);
            return;
        }
        super::dl_root::register_body(ix, me, st, c, &mut found_guard);
    }
    let ready = if rooted {
        pred_ready(ix, dx, &found_guard.dl().lits, c)
    } else {
        max.is_empty() && c.unrooted_pred_ready(&found_guard.dl().lits)
    };
    // For a Pred-ready marker with an interned body literal, that literal is
    // ground. Both substitutions return G → G. Succ and local selection still
    // see the marker, while neither live delivery nor late replay needs it.
    let ground_marker = rooted && super::dl_root::is_marker(c) && c.head()[0].kind() == XL;
    if (ready && !ground_marker)
        || (rooted && mixed_witness_return(ix, me, &found_guard.dl().lits, c))
    {
        // Pred: the clause goes to the predecessors whose role meets its role atoms
        let x = ds(st);
        let Some(cid) = pred_id(x, id, &mut found_guard) else {
            drain_admitted(ix, st, found, &mut found_guard);
            return;
        };
        // a predecessor of a rooted run may reach the context over f_e(u) and finds the
        // role premises itself, with every role over f_e(u). Ordinary Pred delivery and
        // late replay are preserved for every non-root predecessor (gap G6); only the root
        // itself has an independent witness that it already holds its own delivered unit.
        let skip_live = x.given_fact && skip_non_root_live_predc();
        let forward = x.given_fact && found_guard.dl().forwards_facts();
        for &(u, e) in &x.dpreds {
            if x.given_fact && (dx.is_root(u) || skip_live) {
                continue;
            }
            if rooted || role_of(ix, e).is_some_and(|r| meets(ix, c, r)) {
                found_guard.send(u, pred_msg(me, cid, forward));
            }
        }
        if !skip_live {
            for (r, srcs) in &st.back {
                if meets(ix, c, *r) {
                    for &e in &srcs.list {
                        found_guard.send(e, pred_msg(me, cid, forward && !dx.is_root(e)));
                    }
                }
            }
        }
        // the predecessors that register later replay the clauses over the predecessor,
        // which a rooted run's store leaves to this test
        if rooted && let Some(x) = ds_admit(st, &mut found_guard) {
            let _ = x.store.push_pred_admitted(id, &mut found_guard);
        }
        if !rooted || max.is_empty() {
            drain_admitted(ix, st, found, &mut found_guard);
            return;
        }
    }
    // a clause with a ground body literal is cut by `gbody` from non-local ground Hyper,
    // head-side Join, and purely ground/Fc Eq/Factor even when `select_ground` is off
    // (item 1250), while `sel` gates mixed non-local Eq/Factor and (without
    // `sel_partners_x`) Hyper-over-x and Fc-Pred partners
    let (sel, gbody) = if rooted {
        dl(st).map_or((false, false), |x| {
            let s = &x.store.clauses[id as usize];
            (s.sel, s.gbody)
        })
    } else {
        (false, false)
    };
    let sel_x = sel && ready;
    if dx.counting
        && let Some(card) = dx.card.as_deref()
    {
        let changed = if rooted
            && c.body().is_empty()
            && let [l] = c.head()
            && l.kind() == XL
        {
            let v = found_guard.dl().lits.view(*l, |r| dx.inv(ix, r));
            let meter = Meter::new(Bill::Work);
            let hit = card_unit_trigger(ix, card, st, v, &meter, &mut found_guard);
            match (hit, finish_card_meter(meter, &mut found_guard)) {
                (Some(changed), true) => changed,
                _ => {
                    mark_interrupted(st);
                    return;
                }
            }
        } else if c.body().is_empty()
            && c.head().len() >= 2
            && c.head()
                .iter()
                .all(|l| l.kind() == X && card.ex_to_atom.contains_key(&l.atom()))
        {
            // Either the self loop or its unconditional filler disjunction may arrive last.
            let Some(changed) = has_card_self(ix, card, st, &mut found_guard) else {
                mark_interrupted(st);
                return;
            };
            changed
        } else {
            false
        };
        let outcome = if changed {
            algebraic_card_run(ix, card, st, &mut found, &mut found_guard)
        } else if c.head().len() >= 2
            && !c
                .head()
                .iter()
                .any(|l| l.kind() == X && (l.atom() == TOP || st.subs.contains(&l.atom())))
            && c.head().iter().any(|l| {
                l.kind() == X
                    && !st.subs.contains(&l.atom())
                    && (card.by_holder.contains_key(&l.atom())
                        || card.universals.contains_key(&l.atom()))
            })
        {
            algebraic_card_on_disj_clause(ix, card, st, id as usize, &mut found, &mut found_guard)
        } else {
            AlgebraicOutcome::Continue
        };
        match outcome {
            AlgebraicOutcome::Continue => {}
            AlgebraicOutcome::Clash => {
                found_guard.release_to(0);
                return;
            }
            AlgebraicOutcome::Stopped => {
                mark_interrupted(st);
                return;
            }
        }
    }
    let meter = Meter::checks();
    let mut ps: Vec<(Role, Ex)> = Vec::new();
    for &l in max {
        if found_guard.stopped() {
            mark_interrupted(st);
            break;
        }
        let Some(prem_bytes) = side_bytes(c, l) else {
            found_guard.speculative_overflow();
            mark_interrupted(st);
            return;
        };
        let Some(prem_need) = found.held_bytes().checked_add(prem_bytes) else {
            found_guard.speculative_overflow();
            mark_interrupted(st);
            return;
        };
        if !found_guard.ensure_admitted(prem_need) {
            mark_interrupted(st);
            return;
        }
        let prem = side(c, l);
        debug_assert_eq!(side_cap_bytes(&prem), prem_bytes);
        found.set_extra_bytes(prem_bytes);
        if dx.root.is_some()
            && !rooted_max(
                ix,
                me,
                st,
                l,
                &prem,
                &mut found,
                &mut found_guard,
                sel,
                gbody,
                sel_x,
            )
        {
            mark_interrupted(st);
            return;
        }
        match l.kind() {
            X if sel_x => {
                // the universals d stands for over the successors, the one inference over
                // x whose conclusion no predecessor can make
                let d = l.atom();
                found.rule = "all";
                alls(ix, d, &mut ps);
                for &(t, x) in &ps {
                    if !meter.read(1, &found_guard) {
                        mark_interrupted(st);
                        return;
                    }
                    if x == TOP {
                        continue;
                    }
                    for (e, qs) in partners_rf(ix, st, t, false) {
                        if !meter.read(1, &found_guard) {
                            mark_interrupted(st);
                            return;
                        }
                        let add = Lit::f(e, x);
                        if holds_succ(ix, dx, st, add) {
                            continue;
                        }
                        for q in qs {
                            let Some(bytes) = side_parts_bytes(&prem, &q.0, &q.1, None, Some(add))
                            else {
                                found_guard.speculative_overflow();
                                mark_interrupted(st);
                                return;
                            };
                            if !found.push_admitted(
                                bytes,
                                || merge_with_exact(&prem, &q, add),
                                &mut found_guard,
                            ) {
                                mark_interrupted(st);
                                return;
                            }
                        }
                    }
                }
            }
            X => {
                let d = l.atom();
                // a rooted run's holders are in `rooted_max`
                if !rooted && !holder_ne(ix, d, &prem, &mut found, &mut found_guard) {
                    mark_interrupted(st);
                    return;
                }
                let h = ix.head(d);
                found.rule = "unfold";
                match h.node {
                    Node::Conj(a, b) => {
                        for lit in [Lit::x(a), Lit::x(b)] {
                            let atom = lit.atom();
                            if rooted {
                                if !meter.read(1, &found_guard) {
                                    mark_interrupted(st);
                                    return;
                                }
                                if head_x_holds(st, atom) {
                                    continue;
                                }
                                let Some(kept) =
                                    head_x_kept_metered(ix, dx, st, atom, &meter, &found_guard)
                                else {
                                    mark_interrupted(st);
                                    return;
                                };
                                if kept && prem.0.binary_search(&lit).is_ok() {
                                    continue;
                                }
                            }
                            let Some(bytes) = side_parts_bytes(&prem, &[], &[], None, Some(lit))
                            else {
                                found_guard.speculative_overflow();
                                mark_interrupted(st);
                                return;
                            };
                            if !found.push_admitted(
                                bytes,
                                || with_exact(&prem, lit),
                                &mut found_guard,
                            ) {
                                mark_interrupted(st);
                                return;
                            }
                        }
                    }
                    // An existential restriction with no positive occurrence only stands
                    // for what its links give, `r(x, y) ∧ F(y) → ∃r.F(x)`, so in a rooted
                    // run this conditional clause needs no successor (F24, item 1705).
                    // Shrinking the atom to `∃r.F` preserves the clauses without the
                    // unfolding: each mentions it only in a body or as that link's head.
                    Node::Exist(..) if rooted && !h.pos && negative_exist_inert() => {}
                    Node::Exist(r, _) => {
                        if let Some((r, v)) = into_nominal(ix, d) {
                            let inv = |r| dx.inv(ix, r);
                            for xl in [
                                super::dl_clause::XLit::Role(r, RTerm::X, RTerm::C(v)),
                                super::dl_clause::XLit::Atom(h.succ, RTerm::C(v)),
                            ] {
                                let Some(made) = admit_lit(xl, inv, &mut found_guard) else {
                                    mark_interrupted(st);
                                    return;
                                };
                                if let Made::Lit(lit) = made {
                                    let Some(bytes) =
                                        side_parts_bytes(&prem, &[], &[], None, Some(lit))
                                    else {
                                        found_guard.speculative_overflow();
                                        mark_interrupted(st);
                                        return;
                                    };
                                    if !found.push_admitted(
                                        bytes,
                                        || with_exact(&prem, lit),
                                        &mut found_guard,
                                    ) {
                                        mark_interrupted(st);
                                        return;
                                    }
                                }
                            }
                        } else {
                            for lit in [Lit::rl(d, r), Lit::f(d, h.succ)] {
                                if rooted {
                                    if !meter.read(1, &found_guard) {
                                        mark_interrupted(st);
                                        return;
                                    }
                                    if (lit.kind() == F && lit.atom() == TOP)
                                        || holds_succ(ix, dx, st, lit)
                                    {
                                        continue;
                                    }
                                }
                                let Some(bytes) =
                                    side_parts_bytes(&prem, &[], &[], None, Some(lit))
                                else {
                                    found_guard.speculative_overflow();
                                    mark_interrupted(st);
                                    return;
                                };
                                if !found.push_admitted(
                                    bytes,
                                    || with_exact(&prem, lit),
                                    &mut found_guard,
                                ) {
                                    mark_interrupted(st);
                                    return;
                                }
                            }
                        }
                    }
                    _ => {}
                }
                found.rule = "told";
                let skip = match dx.witnesses.get(&d).copied() {
                    Some(w) => match blocked_clause(dx, st, c, d, w, &mut found_guard) {
                        BlockerScan::Blocked => Some(w),
                        BlockerScan::Clear => None,
                        BlockerScan::Aborted => {
                            mark_interrupted(st);
                            return;
                        }
                    },
                    None => None,
                };
                if found_guard.stopped() {
                    mark_interrupted(st);
                    return;
                }
                for &t in ix.told_of(h) {
                    if rooted && !meter.read(1, &found_guard) {
                        mark_interrupted(st);
                        return;
                    }
                    if Some(t) != skip && !dx.skips_weaken(d, t) {
                        let lit = Lit::x(t);
                        if rooted {
                            if head_x_holds(st, t) {
                                continue;
                            }
                            let Some(kept) =
                                head_x_kept_metered(ix, dx, st, t, &meter, &found_guard)
                            else {
                                mark_interrupted(st);
                                return;
                            };
                            if kept && prem.0.binary_search(&lit).is_ok() {
                                continue;
                            }
                        }
                        let Some(bytes) = side_parts_bytes(&prem, &[], &[], None, Some(lit)) else {
                            found_guard.speculative_overflow();
                            mark_interrupted(st);
                            return;
                        };
                        if !found.push_admitted(bytes, || with_exact(&prem, lit), &mut found_guard)
                        {
                            mark_interrupted(st);
                            return;
                        }
                    }
                }
                let Some(c_stable) = (if rooted {
                    premise_stable_metered(ix, dx, st, c.body(), c.head(), &meter, &found_guard)
                } else {
                    Some(false)
                }) else {
                    mark_interrupted(st);
                    return;
                };
                let Some(prem_has_ne) = (if rooted && dx.counting {
                    meter
                        .scan(&prem.1, &found_guard, |l| l.kind() != NE)
                        .map(|no_ne| !no_ne)
                } else {
                    Some(false)
                }) else {
                    mark_interrupted(st);
                    return;
                };
                let d_lit = Lit::x(d);
                found.rule = "conj";
                for &(p, k) in ix.conj_of(h) {
                    if rooted && !meter.read(1, &found_guard) {
                        mark_interrupted(st);
                        return;
                    }
                    let k_lit = Lit::x(k);
                    let Some(k_kept) = (if rooted {
                        head_x_kept_metered(ix, dx, st, k, &meter, &found_guard)
                    } else {
                        Some(false)
                    }) else {
                        mark_interrupted(st);
                        return;
                    };
                    if rooted
                        && (head_x_holds(st, k) || (k_kept && prem.0.binary_search(&k_lit).is_ok()))
                    {
                        continue;
                    }
                    let p_in_prem = rooted && (p == k || prem.1.binary_search(&Lit::x(p)).is_ok());
                    let ok = if rooted {
                        for_each_partner_x_metered(
                            st,
                            &mut found_guard,
                            &meter,
                            p,
                            |pb, ph, without, found_guard| {
                                if k_kept && pb.binary_search(&k_lit).is_ok() {
                                    return true;
                                }
                                if without.is_some() && p_in_prem && !prem_has_ne {
                                    match premise_stable_metered(
                                        ix,
                                        dx,
                                        st,
                                        pb,
                                        ph,
                                        &meter,
                                        &*found_guard,
                                    ) {
                                        Some(true) => return true,
                                        Some(false) => {}
                                        None => return false,
                                    }
                                }
                                if c_stable
                                    && (k == d || (p != d && ph.binary_search(&d_lit).is_ok()))
                                {
                                    if dx.counting {
                                        match meter.scan(ph, &*found_guard, |l| l.kind() != NE) {
                                            Some(true) => return true,
                                            Some(false) => {}
                                            None => return false,
                                        }
                                    } else {
                                        return true;
                                    }
                                }
                                let add = Some(k_lit);
                                let Some(bytes) = side_parts_bytes(&prem, pb, ph, without, add)
                                else {
                                    found_guard.speculative_overflow();
                                    return false;
                                };
                                found.push_admitted(
                                    bytes,
                                    || merge_parts(&prem, pb, ph, without, add),
                                    found_guard,
                                )
                            },
                        )
                    } else {
                        for_each_partner_x(st, p, |pb, ph, without| {
                            let add = Some(k_lit);
                            let Some(bytes) = side_parts_bytes(&prem, pb, ph, without, add) else {
                                found_guard.speculative_overflow();
                                return false;
                            };
                            found.push_admitted(
                                bytes,
                                || merge_parts(&prem, pb, ph, without, add),
                                &mut found_guard,
                            )
                        })
                    };
                    if !ok {
                        mark_interrupted(st);
                        return;
                    }
                }
                found.rule = "disj";
                for &set in ix.disjoint_of(h) {
                    for &m in &dx.sets[set as usize] {
                        if rooted && !meter.read(1, &found_guard) {
                            mark_interrupted(st);
                            return;
                        }
                        if m == d {
                            continue;
                        }
                        let m_in_prem = rooted && prem.1.binary_search(&Lit::x(m)).is_ok();
                        let ok = if rooted {
                            for_each_partner_x_metered(
                                st,
                                &mut found_guard,
                                &meter,
                                m,
                                |pb, ph, without, found_guard| {
                                    if without.is_some() {
                                        if m_in_prem && !prem_has_ne {
                                            match premise_stable_metered(
                                                ix,
                                                dx,
                                                st,
                                                pb,
                                                ph,
                                                &meter,
                                                &*found_guard,
                                            ) {
                                                Some(true) => return true,
                                                Some(false) => {}
                                                None => return false,
                                            }
                                        }
                                        if c_stable && ph.binary_search(&d_lit).is_ok() {
                                            if dx.counting {
                                                match meter
                                                    .scan(ph, &*found_guard, |l| l.kind() != NE)
                                                {
                                                    Some(true) => return true,
                                                    Some(false) => {}
                                                    None => return false,
                                                }
                                            } else {
                                                return true;
                                            }
                                        }
                                    }
                                    let Some(bytes) =
                                        side_parts_bytes(&prem, pb, ph, without, None)
                                    else {
                                        found_guard.speculative_overflow();
                                        return false;
                                    };
                                    found.push_admitted(
                                        bytes,
                                        || merge_parts(&prem, pb, ph, without, None),
                                        found_guard,
                                    )
                                },
                            )
                        } else {
                            for_each_partner_x(st, m, |pb, ph, without| {
                                let Some(bytes) = side_parts_bytes(&prem, pb, ph, without, None)
                                else {
                                    found_guard.speculative_overflow();
                                    return false;
                                };
                                found.push_admitted(
                                    bytes,
                                    || merge_parts(&prem, pb, ph, without, None),
                                    &mut found_guard,
                                )
                            })
                        };
                        if !ok {
                            mark_interrupted(st);
                            return;
                        }
                    }
                }
                if let Some(ids) = dx.by_body.get(&d)
                    && !hyper_x(ix, st, ids, d, &prem, &mut found, &mut found_guard)
                {
                    mark_interrupted(st);
                    return;
                }
                // the universals d stands for, over the predecessor and the successors
                found.rule = "all";
                alls(ix, d, &mut ps);
                let use_virt = virt_univ_enabled(dx, &found_guard);
                if use_virt && ps.len() > 1 {
                    ps.sort_unstable();
                    ps.dedup();
                }
                let holder_eligible =
                    use_virt && prem.1.is_empty() && prem.0.iter().all(|b| b.kind() == X);
                for &(t, x) in &ps {
                    if rooted && !meter.read(1, &found_guard) {
                        mark_interrupted(st);
                        return;
                    }
                    if let Some(i) = roles.inv(t)
                        && dx.carries(i)
                    {
                        let Some(bytes) = side_exact_bytes(prem.0.len() + 1, prem.1.len() + 1)
                        else {
                            found_guard.speculative_overflow();
                            mark_interrupted(st);
                            return;
                        };
                        if !found.push_admitted(
                            bytes,
                            || {
                                let mut pb = Vec::with_capacity(prem.0.len() + 1);
                                pb.extend_from_slice(&prem.0);
                                pb.push(Lit::ry(i));
                                let mut ph = Vec::with_capacity(prem.1.len() + 1);
                                ph.extend_from_slice(&prem.1);
                                ph.push(Lit::y(x));
                                (pb, ph)
                            },
                            &mut found_guard,
                        ) {
                            mark_interrupted(st);
                            return;
                        }
                    }
                    if use_virt && dx.virt_univ_role_safe(t) {
                        if x != TOP && t < dx.base && dx.reaches(t) && dx.carries(t) {
                            if holder_eligible && x != BOTTOM {
                                if !virt_on_holder(
                                    ix,
                                    st,
                                    t,
                                    x,
                                    VirtHolderPrem::Clause(id),
                                    &mut found,
                                    &mut found_guard,
                                ) {
                                    return;
                                }
                            } else if !virt_record_ineligible_holder(
                                st,
                                t,
                                x,
                                Some((id, d)),
                                &mut found_guard,
                            ) || !virt_materialize_ineligible_holder(
                                ix,
                                st,
                                t,
                                x,
                                &prem,
                                &mut found,
                                &mut found_guard,
                            ) {
                                return;
                            }
                        }
                    } else if !(rooted && x == TOP) {
                        for (e, qs) in partners_rf(ix, st, t, false) {
                            if rooted && !meter.read(1, &found_guard) {
                                mark_interrupted(st);
                                return;
                            }
                            let add = Lit::f(e, x);
                            if rooted && holds_succ(ix, dx, st, add) {
                                continue;
                            }
                            for q in qs {
                                let Some(bytes) =
                                    side_parts_bytes(&prem, &q.0, &q.1, None, Some(add))
                                else {
                                    found_guard.speculative_overflow();
                                    mark_interrupted(st);
                                    return;
                                };
                                if !found.push_admitted(
                                    bytes,
                                    || merge_with_exact(&prem, &q, add),
                                    &mut found_guard,
                                ) {
                                    mark_interrupted(st);
                                    return;
                                }
                            }
                        }
                    }
                }
                if dx.counting {
                    if let Some(&(n, q)) = dx.atmost.get(&d)
                        && !at_most(
                            ix,
                            st,
                            n,
                            q,
                            Holder::Prem(&prem),
                            None,
                            &[],
                            &mut found,
                            &mut found_guard,
                        )
                    {
                        mark_interrupted(st);
                        return;
                    }
                    if let Some(ids) = dx.lazy_by_guard.get(&d) {
                        for &id in ids {
                            let (_, n, q, ref head) = dx.lazy[id as usize];
                            if !at_most(
                                ix,
                                st,
                                n,
                                q,
                                Holder::Prem(&prem),
                                None,
                                head,
                                &mut found,
                                &mut found_guard,
                            ) {
                                mark_interrupted(st);
                                return;
                            }
                        }
                    }
                    if !on_filler(ix, st, d, &prem, &mut found, &mut found_guard) {
                        mark_interrupted(st);
                        return;
                    }
                    if !at_most_self(ix, st, d, &prem, &mut found, &mut found_guard) {
                        mark_interrupted(st);
                        return;
                    }
                }
            }
            F | RL | EQ | NE => {
                let e = l.fun();
                let had = dl(st).is_some_and(|x| x.edge_target(e).is_some());
                // Succ: the successor takes the marker
                let Some(v) = target(ix, me, st, e, &mut found_guard) else {
                    mark_interrupted(st);
                    return;
                };
                let edge_v = v;
                // the late rule's replay takes the clauses with every partner, this
                // premise included, so the replay below skips v
                let replayed = late_rules(dx)
                    && !had
                    && dl(st).is_some_and(|x| x.edge_target(e).is_some())
                    && late(
                        ix,
                        me,
                        st,
                        e,
                        v,
                        "edge",
                        false,
                        &mut found,
                        &mut found_guard,
                    );
                if found_guard.stopped() {
                    mark_interrupted(st);
                    return;
                }
                match l.kind() {
                    F => send_hyp(ix, st, v, l.atom(), &mut found_guard),
                    RL if virt_univ_enabled(dx, &found_guard)
                        && dx.virt_univ_role_safe(l.atom()) =>
                    {
                        let rl_eligible = dx.virt_univ_fun_safe(ix, e)
                            && prem.1.is_empty()
                            && prem.0.iter().all(|b| b.kind() == X);
                        if rl_eligible {
                            let v2 = st
                                .subs
                                .contains(&e)
                                .then_some(ix.head(e).succ)
                                .filter(|&w| w != edge_v);
                            if !virt_on_edge(
                                ix,
                                st,
                                e,
                                VirtRolePrem::Clause(id, l.atom()),
                                edge_v,
                                v2,
                                &prem,
                                &mut found,
                                &mut found_guard,
                            ) {
                                return;
                            }
                            if dx.counting
                                && !on_rl_rdis(
                                    ix,
                                    st,
                                    e,
                                    l.atom(),
                                    &prem,
                                    &mut found,
                                    &mut found_guard,
                                )
                            {
                                mark_interrupted(st);
                                return;
                            }
                        } else {
                            if !virt_record_ineligible_rl(st, l.atom(), e, id, &mut found_guard) {
                                return;
                            }
                            if !on_rl(ix, st, e, l.atom(), &prem, &mut found, &mut found_guard) {
                                mark_interrupted(st);
                                return;
                            }
                        }
                    }
                    RL if !on_rl(ix, st, e, l.atom(), &prem, &mut found, &mut found_guard) => {
                        mark_interrupted(st);
                        return;
                    }
                    _ => {}
                }
                // a new certificate that e(x) is in a class of a disjointness set: the
                // clauses with an equality or inequality of e(x) are derived again, which
                // simplifies them whatever order they came in, and the shorter clause
                // subsumes the old one
                if dx.counting
                    && l.kind() == F
                    && !again(ix, st, id, c, &mut found, &mut found_guard)
                {
                    mark_interrupted(st);
                    return;
                }
                // a rooted run has its own equality rules
                if dx.counting && dx.root.is_none() {
                    let ok = if l.kind() == EQ {
                        on_eq(ix, st, Some(id), l, &prem, &mut found, &mut found_guard)
                    } else {
                        into_eq(ix, st, Some(id), l, &prem, &mut found, &mut found_guard)
                    };
                    if !ok {
                        mark_interrupted(st);
                        return;
                    }
                }
                if matches!(l.kind(), F | RL) && into_nominal(ix, e).is_none() {
                    // Pred with the clauses the successors of e sent: the one registered with,
                    // and the EL one when e is a unit
                    let mut es = [0 as Ex; 2];
                    let mut es_len = 0usize;
                    if let Some(w) = dl(st).and_then(|x| x.edge_target(e)) {
                        es[es_len] = w;
                        es_len += 1;
                    }
                    if st.subs.contains(&e) && !es[..es_len].contains(&ix.head(e).succ) {
                        es[es_len] = ix.head(e).succ;
                        es_len += 1;
                    }
                    for &v in &es[..es_len] {
                        if replayed && v == edge_v {
                            continue;
                        }
                        if !dx.counting && !charge_pred_replay(st, v, &mut found_guard) {
                            mark_interrupted(st);
                            return;
                        }
                        let cids = dl(st)
                            .and_then(|x| x.pred_in.get(&v))
                            .map_or(&[][..], Vec::as_slice);
                        // Count even a rejected premise, in both counting and
                        // non-counting runs. A fresh activation can resume a short scan.
                        let mut reads = st.pred_replay_reads;
                        for &cid in cids {
                            reads += 1;
                            if reads == 32 {
                                if !found_guard.go_on() {
                                    mark_interrupted(st);
                                    return;
                                }
                                reads = 0;
                            }
                            if !pred(
                                ix,
                                st,
                                e,
                                cid,
                                Some((l, &prem)),
                                &mut found,
                                &mut found_guard,
                            ) {
                                mark_interrupted(st);
                                return;
                            }
                        }
                        st.pred_replay_reads = reads;
                    }
                }
            }
            XL if rooted
                && !super::dl_root::on_max(
                    ix,
                    me,
                    st,
                    c,
                    l,
                    &prem,
                    &mut found,
                    &mut found_guard,
                    gbody,
                ) =>
            {
                mark_interrupted(st);
                return;
            }
            _ => {}
        }
        drop(prem);
        found.set_extra_bytes(0);
        found_guard.release_to(found.held_bytes());
    }
    drop(ps);
    debug_assert_eq!(found.extra_bytes(), 0);
    drain_admitted(ix, st, found, &mut found_guard);
}

/// Sends the successor `v` the marker of `a`, unless the successor's core has it.
pub(super) fn send_hyp<S: Sink>(ix: &Index, st: &mut State, v: Ex, a: Ex, out: &mut S) {
    if a == TOP || dl(st).is_some_and(|x| x.sent.contains(&(v, a))) {
        return;
    }
    let mut core = Vec::new();
    if !dix(ix).of_hyp.contains_key(&v) {
        out.core(ix, v, &mut core);
    }
    if core.binary_search(&a).is_err() {
        let Some(x) = ds_admit(st, out) else { return };
        match set_insert_admit(&mut x.sent, (v, a), out) {
            Some(true) => out.send(v, Concl::Hyp(a)),
            Some(false) => {}
            None => x.store.interrupted = true,
        }
    }
}

/// The successor that e's literals go to. The context keeps the one it registered with.
/// Otherwise the cautious strategy takes the EL successor when e is a unit, whose core is
/// e's filler with the role's range, and else the hypothetical successor, with the empty
/// core. The eager strategy takes the context whose core is what holds of the successor
/// for certain: the EL successor when that is all, and else the hypothetical successor
/// for nothing, the context of the one atom, or that of the conjunction. A successor the
/// context registers with takes the markers of the EL core's atoms it lacks.
fn target<S: Sink>(ix: &Index, me: Ex, st: &mut State, e: Ex, out: &mut S) -> Option<Ex> {
    let dx = dix(ix);
    let unit = st.subs.contains(&e);
    let h = dx.hyp.get(&e).copied().unwrap_or(TOP);
    let succ = ix.head(e).succ;
    if let Some(v) = dl(st).and_then(|x| x.edge_target(e)) {
        return Some(v);
    }
    let v = if out.dl().eager {
        let mut k1: Vec<Ex> = Vec::new();
        if unit {
            k1.extend(dx.cores.get(&e).into_iter().flat_map(|c| c.iter().copied()));
        }
        if let Some(x) = dl(st) {
            for i in x.store.with_succ_fun(e) {
                let c = &x.store.clauses[i as usize].c;
                if let ([], [l]) = (c.body(), c.head())
                    && l.kind() == F
                {
                    k1.push(l.atom());
                }
            }
        }
        k1.retain(|&a| a != TOP);
        k1.sort_unstable();
        k1.dedup();
        if unit && dx.cores.get(&e).is_some_and(|c| **c == *k1) {
            return Some(succ);
        }
        match k1.as_slice() {
            [] => h,
            [a] => *a,
            _ => out.conjunction(&k1)?,
        }
    } else {
        if unit {
            return Some(succ);
        }
        h
    };
    let Some(x) = ds_admit(st, out) else {
        return Some(v);
    };
    if !x.insert_edge_admit(e, v, out) {
        x.store.interrupted = true;
        return Some(v);
    }
    out.send(v, Concl::DEdge(me, e));
    if dx.root.is_some() {
        super::dl_root::new_succ(st, v, out);
    }
    if let Some(core) = dx.cores.get(&e) {
        for &a in core.iter() {
            send_hyp(ix, st, v, a, out);
        }
    }
    Some(v)
}

#[cfg(test)]
mod tests {
    use super::super::Error;
    use super::super::admission_test::{Point, with_point_hook};
    use super::*;
    use std::cell::Cell;
    use std::rc::Rc;

    /// Lists that stress the partition: random keys with few and many repeats, sorted,
    /// reversed, constant and organ-pipe runs, at lengths around the insertion cutoff
    /// and well past it.
    fn key_lists() -> Vec<Vec<u32>> {
        let mut lists = Vec::new();
        let mut seed = 0x9E37_79B9_7F4A_7C15u64;
        let mut next = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        for n in [0, 1, 2, 3, 15, 16, 17, 31, 32, 33, 64, 100, 257, 1000, 4097] {
            lists.push((0..n as u32).collect());
            lists.push((0..n as u32).rev().collect());
            lists.push(vec![7; n]);
            lists.push((0..n as u32).map(|i| i.min(n as u32 - 1 - i)).collect());
            for span in [2, 16, u64::from(u32::MAX)] {
                lists.push((0..n).map(|_| (next() % span) as u32).collect());
            }
        }
        lists
    }

    #[test]
    fn sort_polled_keys_sorts_as_the_standard_sort_does() {
        for list in key_lists() {
            let mut want = list.clone();
            want.sort_unstable();
            let mut got = list.clone();
            let mut ticks = 0usize;
            let done = sort_polled_keys(&mut got, &mut |n| {
                ticks += n;
                Ok::<(), ()>(())
            });
            assert_eq!(done, Ok(()));
            assert_eq!(got, want, "{list:?}");
            // every step polls, and the fallback keeps the work within n log n
            let n = list.len().max(2);
            let bound = 16 * n * (usize::BITS - n.leading_zeros()) as usize;
            assert!(ticks <= bound, "{} ticks for {} keys", ticks, list.len());
            assert!(list.len() < 2 || ticks >= list.len() - 1);
        }
    }

    #[test]
    fn sort_polled_keys_stops_at_the_failing_poll_and_loses_no_key() {
        for list in key_lists() {
            let mut total = 0usize;
            sort_polled_keys(&mut list.clone(), &mut |n| {
                total += n;
                Ok::<(), ()>(())
            })
            .unwrap();
            let mut want = list.clone();
            want.sort_unstable();
            for stop_at in [1, 2, total / 2, total] {
                if stop_at == 0 || stop_at > total {
                    continue;
                }
                let mut got = list.clone();
                let mut ticks = 0usize;
                let stopped = sort_polled_keys(&mut got, &mut |n| {
                    ticks += n;
                    if ticks >= stop_at { Err(()) } else { Ok(()) }
                });
                assert_eq!(stopped, Err(()));
                assert_eq!(ticks, stop_at, "no step runs after the poll that stops");
                got.sort_unstable();
                assert_eq!(got, want, "a stopped sort keeps every key");
            }
        }
    }

    /// Owned strings, which the sort moves by swaps and compares through a reference
    /// to the pivot's place in the slice.
    fn owned_lists() -> Vec<Vec<String>> {
        key_lists()
            .into_iter()
            .map(|list| list.iter().map(|k| format!("urn:k:{k:010}")).collect())
            .collect()
    }

    #[test]
    fn sort_polled_sorts_owned_values_as_the_standard_sort_does() {
        for list in owned_lists() {
            let mut want = list.clone();
            want.sort_unstable();
            let mut got = list.clone();
            let mut ticks = 0usize;
            let done = sort_polled(&mut got, &mut |n| {
                ticks += n;
                Ok::<(), ()>(())
            });
            assert_eq!(done, Ok(()));
            assert_eq!(got, want, "{list:?}");
            // the heapsort gives the same list, since equal elements are interchangeable
            let mut heap = list.clone();
            sort_polled_by(&mut heap, String::lt, &mut |_| Ok::<(), ()>(())).unwrap();
            assert_eq!(heap, want);
            // every step polls, and the fallback keeps the work within n log n
            let n = list.len().max(2);
            let bound = 16 * n * (usize::BITS - n.leading_zeros()) as usize;
            assert!(ticks <= bound, "{} ticks for {} values", ticks, list.len());
            assert!(list.len() < 2 || ticks >= list.len() - 1);
        }
    }

    #[test]
    fn sort_polled_stops_at_the_failing_poll_and_loses_no_value() {
        for list in owned_lists() {
            let mut total = 0usize;
            sort_polled(&mut list.clone(), &mut |n| {
                total += n;
                Ok::<(), ()>(())
            })
            .unwrap();
            let mut want = list.clone();
            want.sort_unstable();
            for stop_at in [1, 2, total / 2, total] {
                if stop_at == 0 || stop_at > total {
                    continue;
                }
                let mut got = list.clone();
                let mut ticks = 0usize;
                let stopped = sort_polled(&mut got, &mut |n| {
                    ticks += n;
                    if ticks >= stop_at { Err(()) } else { Ok(()) }
                });
                assert_eq!(stopped, Err(()));
                assert_eq!(ticks, stop_at, "no step runs after the poll that stops");
                got.sort_unstable();
                assert_eq!(got, want, "a stopped sort keeps every value");
            }
        }
    }

    #[test]
    fn sort_polled_keeps_its_bound_on_alternating_runs() {
        // A long list of distinct values that alternates between a rising and a falling
        // run sorts as the standard sort does, within the bound on the work that the
        // heapsort of an uneven range keeps.
        let n = 1usize << 14;
        let mut list: Vec<u64> = (0..n as u64)
            .map(|i| if i % 2 == 0 { i } else { n as u64 * 2 - i })
            .collect();
        let mut want = list.clone();
        want.sort_unstable();
        let mut ticks = 0usize;
        sort_polled(&mut list, &mut |k| {
            ticks += k;
            Ok::<(), ()>(())
        })
        .unwrap();
        assert_eq!(list, want);
        assert!(ticks <= 16 * n * (usize::BITS - n.leading_zeros()) as usize);
    }

    #[test]
    fn sort_polled_sorts_nearly_ordered_runs_without_the_heapsort() {
        // The names of a file's assertions arrive nearly in order: a rising run of
        // subjects, each stated twice, with the object of an assertion after them. A
        // median of the first, middle and last element splits such runs unevenly, and
        // the heapsort that then took the long ranges compares twice at every step.
        thread_local! {
            static COMPARED: Cell<usize> = const { Cell::new(0) };
        }
        #[derive(PartialEq, Eq, Clone, Debug)]
        struct Name(u64);
        impl PartialOrd for Name {
            fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
                Some(self.cmp(other))
            }
        }
        impl Ord for Name {
            fn cmp(&self, other: &Self) -> std::cmp::Ordering {
                COMPARED.with(|c| c.set(c.get() + 1));
                self.0.cmp(&other.0)
            }
        }
        let subjects = 1u64 << 14;
        let mut list: Vec<Name> = Vec::new();
        for i in 0..subjects {
            list.extend([Name(i), Name(i), Name(i * 7919 % subjects)]);
        }
        let mut want = list.clone();
        want.sort();
        let n = list.len();
        let digits = (usize::BITS - n.leading_zeros()) as usize;
        COMPARED.with(|c| c.set(0));
        let mut ticks = 0usize;
        sort_polled(&mut list, &mut |k| {
            ticks += k;
            Ok::<(), ()>(())
        })
        .unwrap();
        let compared = COMPARED.with(Cell::get);
        assert_eq!(list, want);
        assert!(ticks <= 16 * n * digits);
        // the partitions alone compare about n log n times, and the heapsort of the
        // uneven ranges took the count past half as many again
        assert!(
            compared <= n * digits * 5 / 4,
            "{compared} comparisons of {n} names"
        );
        // a list in order, with its repeats, returns after one pass
        COMPARED.with(|c| c.set(0));
        let mut ticks = 0usize;
        sort_polled(&mut list, &mut |k| {
            ticks += k;
            Ok::<(), ()>(())
        })
        .unwrap();
        assert_eq!(list, want);
        assert_eq!(COMPARED.with(Cell::get), n - 1);
        assert_eq!(ticks, n - 1);
        // and a stop during that pass leaves the list as it was
        let mut polls = 0usize;
        let stopped = sort_polled(&mut list, &mut |k| {
            polls += k;
            if polls >= n / 2 { Err(()) } else { Ok(()) }
        });
        assert_eq!(stopped, Err(()));
        assert_eq!(list, want);
    }

    fn stop_during_first_clause_key(old: &DlIx, new: &DlIx, stop_at: usize) {
        let built = Rc::new(Cell::new(false));
        let on_point = built.clone();
        let polls = Cell::new(0);
        let mut changed = [false];
        let stopped = with_point_hook(
            move |point| {
                if point == Point::DlClauseKeysBuilt {
                    on_point.set(true);
                }
            },
            || {
                new.changed(old, &mut changed, &|| {
                    polls.set(polls.get() + 1);
                    if !built.get() && polls.get() == stop_at {
                        Err(Error::Cancelled)
                    } else {
                        Ok(())
                    }
                })
            },
        );
        assert_eq!(stopped, Err(Error::Cancelled));
        assert!(!built.get());

        let mut fresh = [false];
        new.changed(old, &mut fresh, &|| Ok::<_, Error>(()))
            .unwrap();
        assert_eq!(fresh, [false]);
    }

    #[test]
    fn dl_changed_polls_while_sorting_one_wide_clause_head() {
        let head: Vec<Ex> = (2..2 + (POLL_CHANGED * 3) as Ex).collect();
        let mut reversed: Vec<Ex> = head.iter().copied().rev().collect();
        reversed[0] = reversed[1];
        let old = DlIx {
            clauses: vec![(Box::new([TOP]), reversed.into_boxed_slice())],
            ..DlIx::default()
        };
        let new = DlIx {
            clauses: vec![(Box::new([TOP]), head[..head.len() - 1].into())],
            ..DlIx::default()
        };
        // The first three polls copy the head. Stop during the next chunk of sorting.
        stop_during_first_clause_key(&old, &new, 4);
    }

    #[test]
    fn dl_changed_polls_while_hashing_one_wide_clause_body() {
        let ix = DlIx {
            clauses: vec![(
                vec![TOP; POLL_CHANGED * 3].into_boxed_slice(),
                Box::new([2, 3]),
            )],
            ..DlIx::default()
        };
        stop_during_first_clause_key(&ix, &ix, 2);
    }

    #[test]
    fn dl_changed_polls_inside_one_equal_wide_clause_lookup() {
        let ix = DlIx {
            clauses: vec![(
                vec![TOP; POLL_CHANGED * 4].into_boxed_slice(),
                Box::new([2, 3]),
            )],
            ..DlIx::default()
        };
        let passes = Rc::new(Cell::new(0));
        let on_point = passes.clone();
        let polls = Cell::new(0);
        let mut changed = [false];
        let stopped = with_point_hook(
            move |point| {
                if point == Point::DlClauseDifferenceWalked {
                    on_point.set(on_point.get() + 1);
                }
            },
            || {
                ix.changed(&ix, &mut changed, &|| {
                    if passes.get() == 1 {
                        polls.set(polls.get() + 1);
                        // Skip the first pass's boundary poll and one more poll.
                        if polls.get() == 3 {
                            return Err(Error::Cancelled);
                        }
                    }
                    Ok(())
                })
            },
        );
        assert_eq!(stopped, Err(Error::Cancelled));
        assert_eq!(passes.get(), 1);

        let mut fresh = [false];
        ix.changed(&ix, &mut fresh, &|| Ok::<_, Error>(())).unwrap();
        assert_eq!(fresh, [false]);
    }

    #[test]
    fn dl_changed_polls_inside_one_equal_wide_successor_core() {
        let core: Box<[Ex]> = (2..2 + (POLL_CHANGED * 3) as Ex).collect();
        let old = DlIx {
            cores: [(TOP, core.clone())].into_iter().collect(),
            ..DlIx::default()
        };
        let new = DlIx {
            cores: [(TOP, core), (BOTTOM, Box::from([]))].into_iter().collect(),
            ..DlIx::default()
        };
        let polls = Cell::new(0);
        let mut changed = [false; 2];
        let stopped = new.changed(&old, &mut changed, &|| {
            polls.set(polls.get() + 1);
            // With no clauses and just two marks, only core equality can add a poll
            // after the three clause pass boundaries.
            if polls.get() == 4 {
                Err(Error::Timeout)
            } else {
                Ok(())
            }
        });
        assert_eq!(stopped, Err(Error::Timeout));

        let mut fresh = [false; 2];
        new.changed(&old, &mut fresh, &|| Ok::<_, Error>(()))
            .unwrap();
        assert_eq!(fresh, [false, true]);
        fresh.fill(false);
        old.changed(&new, &mut fresh, &|| Ok::<_, Error>(()))
            .unwrap();
        assert_eq!(fresh, [false, true]);
    }

    #[test]
    fn dl_clause_key_lookup_compares_colliding_keys_exactly() {
        let poll = || Ok::<_, Error>(());
        let mut work = ChangedPoll {
            ticks: 0,
            poll: &poll,
        };
        let mut keys = HashTable::with_capacity(2);
        let key = ClauseKey::new(&[TOP], &[2, 3], &mut work).unwrap();
        let fingerprint = key.fingerprint;
        keys.insert_unique(fingerprint, key, |key| key.fingerprint);
        for (body, head) in [([BOTTOM], [2, 3]), ([TOP], [2, 4])] {
            let mut other = ClauseKey::new(&body, &head, &mut work).unwrap();
            other.fingerprint = fingerprint;
            assert!(!other.in_table(&keys, &mut work).unwrap());
        }
        let equal = ClauseKey::new(&[TOP], &[3, 2, 3], &mut work).unwrap();
        assert!(equal.in_table(&keys, &mut work).unwrap());
    }

    /// A sink that counts the charges, releases and derived conclusions of [`fold`].
    #[derive(Default)]
    struct Charges {
        reserved: usize,
        released: usize,
        releases: usize,
        work: usize,
        /// the work past which the run stops, as a bound on derived conclusions does
        limit: Option<usize>,
        /// the bytes past which a reservation fails, as the memory budget does
        budget: Option<usize>,
    }

    impl Sink for Charges {
        fn send(&mut self, _: Ex, _: Concl) {}
        fn me(&mut self, _: Concl) {}
        // a reservation checks the bounds too, as the saturation's does
        fn reserve_data(&mut self, bytes: usize) -> bool {
            let ok = self.go_on()
                && self
                    .budget
                    .is_none_or(|b| self.reserved - self.released + bytes <= b);
            if ok {
                self.reserved += bytes;
            }
            ok
        }
        fn release_data(&mut self, bytes: usize) {
            self.released += bytes;
            self.releases += 1;
        }
        fn commit_dl(&mut self, _: usize, _: usize) {}
        fn worked(&mut self, n: usize) {
            self.work += n;
        }
        fn go_on(&self) -> bool {
            self.limit.is_none_or(|l| self.work <= l)
        }
    }

    fn index() -> Index {
        let mut it = super::super::index::Interner::new();
        Index::build(
            &super::super::index::Axioms::default(),
            &mut it,
            None,
            &|| false,
        )
        .unwrap()
    }

    fn side(head: &[Ex]) -> Side {
        (Vec::new(), head.iter().map(|&a| Lit::x(a)).collect())
    }

    /// The ordinary-edge rule before filtering the processed holder keys.
    fn univ_over_scan(ix: &Index, st: &State, f: Ex, r: Role, prem: &Side) -> Vec<Side> {
        let dx = dix(ix);
        let mut out = Vec::new();
        if r >= dx.base {
            return out;
        }
        for &(s, x) in &st.props {
            if let Some(t) = ix.roles.inv(s)
                && (dx.counting || dx.reaches(t))
                && dx.carries(t)
                && ix.roles.sub(r, t)
            {
                out.push(with_exact(prem, Lit::f(f, x)));
            }
        }
        let store = &dl(st).unwrap().store;
        let mut holders: Vec<_> = store.by_x.keys().copied().collect();
        holders.sort_unstable();
        let mut ps = Vec::new();
        for b in holders {
            if st.subs.contains(&b) {
                continue;
            }
            alls(ix, b, &mut ps);
            for &(t, c) in &ps {
                if ix.roles.sub(r, t) {
                    for id in store.with_x(b) {
                        let cl = &store.clauses[id as usize].c;
                        out.push(merge_parts(
                            prem,
                            cl.body(),
                            cl.head(),
                            Some(Lit::x(b)),
                            Some(Lit::f(f, c)),
                        ));
                    }
                }
            }
        }
        out
    }

    #[test]
    fn dl_table_comparison_polls_inside_equal_rows() {
        let wide = POLL_CHANGED * 2;
        let mut tables = Vec::new();
        tables.push(DlIx {
            irreflexive: vec![false; wide],
            ..DlIx::default()
        });

        let mut counting = DlIx {
            counting: true,
            ..DlIx::default()
        };
        counting
            .lazy
            .push((None, 1, 0, vec![TOP; wide].into_boxed_slice()));
        tables.push(counting);
        let mut counting = DlIx {
            counting: true,
            ..DlIx::default()
        };
        counting.ne_of.insert(TOP, vec![TOP; wide]);
        tables.push(counting);
        let mut counting = DlIx {
            counting: true,
            ..DlIx::default()
        };
        counting
            .blockers
            .insert(TOP, vec![TOP; wide].into_boxed_slice());
        tables.push(counting);
        let mut counting = DlIx {
            counting: true,
            ..DlIx::default()
        };
        counting
            .skip_weaken
            .insert(TOP, vec![TOP; wide].into_boxed_slice());
        tables.push(counting);

        let found: Vec<_> = tables
            .iter()
            .map(|ix| {
                let polls = std::cell::Cell::new(0);
                // Counted rows other than irreflexivity are scanned after the initial
                // table poll. Refuse only at the next poll, inside that row.
                ix.same_tables_with_stop(ix, &|| {
                    let n = polls.get() + 1;
                    polls.set(n);
                    n == if ix.counting { 2 } else { 1 }
                })
            })
            .collect();
        assert_eq!(found, vec![None; tables.len()]);
    }

    #[test]
    fn ordinary_universals_match_the_unfiltered_holder_scan() {
        use super::super::dl_clause::Rooted;
        use super::super::dl_norm::{Allowed, normalize};
        use super::super::index::{Axioms, Interner};
        use crate::model::{Class, ObjectProperty};
        use std::fmt::Write;

        for dense in [false, true] {
            let mut inclusions = String::new();
            if dense {
                for (i, sub) in ["p", "q", "r", "s"].into_iter().enumerate() {
                    for sup in &["p", "q", "r", "s"][i + 1..] {
                        writeln!(inclusions, "SubObjectPropertyOf(:{sub} :{sup})").unwrap();
                    }
                }
            } else {
                inclusions.push_str("SubObjectPropertyOf(:p :s)");
            }
            let doc = crate::ofn_read::parse(&format!(
                "Prefix(:=<http://ex.org/>) Ontology(
                    {inclusions}
                    TransitiveObjectProperty(:t)
                    SubClassOf(:A ObjectUnionOf(:B ObjectAllValuesFrom(:t :C)))
                    SubClassOf(:A ObjectAllValuesFrom(:p :C))
                    SubClassOf(:A ObjectAllValuesFrom(:s :C))
                    SubClassOf(:A ObjectAllValuesFrom(:s :D))
                    SubClassOf(:A ObjectSomeValuesFrom(:p :D))
                    SubClassOf(ObjectSomeValuesFrom(ObjectInverseOf(:p) :N) :C)
                    SubClassOf(ObjectSomeValuesFrom(ObjectInverseOf(:s) :N) :D)
                )"
            ))
            .unwrap();
            let mut it = Interner::new();
            let mut ax = Axioms::default();
            let kinds: Vec<_> = doc.axioms.iter().map(|a| &a.kind).collect();
            for kind in &kinds {
                super::super::index::normalize(kind, &mut it, &mut ax);
            }
            let (_, dl_ax) = normalize(
                &kinds,
                &mut it,
                &mut ax,
                None,
                &|| false,
                Allowed::default(),
            )
            .unwrap()
            .unwrap();
            let named = |name| Class::new(format!("http://ex.org/{name}"));
            let [a, b, c, d, negative] =
                ["A", "B", "C", "D", "N"].map(|name| it.class_ex(&named(name)).unwrap());
            let property = |name| ObjectProperty::new(format!("http://ex.org/{name}"));
            let p = it.object_role_id(&property("p")).unwrap();
            let s = it.object_role_id(&property("s")).unwrap();
            let plain = it.get(&Node::Forall(p, c)).unwrap();
            let covering = it.get(&Node::Forall(s, c)).unwrap();
            let unit = it.get(&Node::Forall(s, d)).unwrap();
            let f = it.get(&Node::Exist(p, d)).unwrap();
            let transition = ax
                .subs
                .iter()
                .find_map(|&(source, universal)| {
                    (matches!(it.nodes[source as usize], Node::Fresh(_))
                        && matches!(
                            it.nodes[universal as usize],
                            Node::Forall(_, target) if matches!(it.nodes[target as usize], Node::Fresh(_))
                        ))
                    .then_some(universal)
                })
                .expect("normalization generates a transition between automaton states");

            ax.dl = Some(Box::new(dl_ax));
            for rooted in [false, true] {
                if rooted {
                    ax.dl.as_mut().unwrap().root = Some(it.fresh_class());
                }
                let ix = Index::build(&ax, &mut it, None, &|| false).unwrap();
                let dx = dix(&ix);
                assert!(dx.may_have_universal(negative));
                assert!(dx.may_have_universal(transition));
                assert!(!dx.may_have_universal(b));
                assert!(dx.may_have_universal(it.nodes.len() as Ex));
                assert!(dx.may_have_universal(it.nodes.len().div_ceil(64) as Ex * 64));

                let mut st = State::default();
                let store = &mut ds(&mut st).store;
                for (holder, condition) in [
                    (transition, a),
                    (plain, b),
                    (covering, b),
                    (negative, a),
                    (unit, a),
                    (b, a),
                    (plain, d),
                    (plain, c),
                ] {
                    let mut head = vec![Lit::x(holder)];
                    if holder == plain && condition == c {
                        head.push(Lit::x(b));
                    }
                    assert!(
                        store
                            .add(Clause::new(vec![Lit::x(condition)], head))
                            .is_some()
                    );
                }
                let lits = Lits::default();
                let order = Rooted {
                    ix: &ix,
                    lits: &lits,
                    inv: &|r| ix.roles.inv(r),
                    ground_total: true,
                    total_named: false,
                };
                let mut max = Vec::new();
                while store
                    .next(&ix, rooted.then_some(&order), &mut max)
                    .is_some()
                {}
                assert_eq!(store.by_x.len(), 6);
                let ids = &store.by_x[&plain];
                assert_eq!(ids.len(), 3);
                store.clauses[ids[0] as usize].sel = true;
                store.clauses[ids[1] as usize].set_dead_for_test(true);
                st.subs.insert(unit);

                let prem = (vec![Lit::x(a)], vec![Lit::x(b)]);
                let expected = univ_over_scan(&ix, &st, f, p, &prem);
                assert_eq!(expected.len(), 5);
                let repeated = (vec![Lit::x(a), Lit::x(b)], vec![Lit::x(b), Lit::f(f, c)]);
                assert_eq!(expected.iter().filter(|&s| *s == repeated).count(), 2);
                let residual = vec![Lit::x(b), Lit::x(b), Lit::f(f, c)];
                assert!(expected.iter().any(|(_, head)| *head == residual));
                let Node::Forall(transition_role, target) = ix.head(transition).node else {
                    unreachable!();
                };
                assert!(
                    univ_over_scan(&ix, &st, f, transition_role, &prem)
                        .iter()
                        .any(|(_, head)| head.contains(&Lit::f(f, target)))
                );

                for (budget, work, limit) in [(Some(0), 0, None), (None, 1, Some(0))] {
                    let mut out = Charges {
                        budget,
                        work,
                        limit,
                        ..Charges::default()
                    };
                    let mut found = Found::default();
                    assert!(!univ_over(
                        &ix,
                        &st,
                        f,
                        p,
                        &prem,
                        &mut found,
                        &mut Guard::new(&mut out)
                    ));
                    assert!(found.one.is_empty());
                    assert_eq!(out.reserved, out.released);
                }

                st.props.push((ix.roles.inv(s).unwrap(), d));
                for r in 0..=dx.base {
                    let expected = univ_over_scan(&ix, &st, f, r, &prem);
                    if r == p {
                        assert_eq!(expected.len(), 6);
                        assert_eq!(expected[0], with_exact(&prem, Lit::f(f, d)));
                    }
                    let mut out = Charges::default();
                    let mut found = Found::default();
                    assert!(univ_over(
                        &ix,
                        &st,
                        f,
                        r,
                        &prem,
                        &mut found,
                        &mut Guard::new(&mut out)
                    ));
                    assert_eq!(
                        found.one_sides(),
                        expected,
                        "dense={dense} rooted={rooted} role={r}"
                    );
                    assert!(found.one.iter().all(|(_, rule)| *rule == "univ"));
                    assert_eq!(out.reserved, out.released);
                }
            }
        }
    }

    /// Runs [`fold`] over the lists and gives the heads in derivation order.
    fn folded(lists: &[Vec<Side>], out: &mut Charges) -> Vec<Vec<Lit>> {
        struct CollectHeads(std::cell::RefCell<Vec<Vec<Lit>>>);
        impl Deriver for CollectHeads {
            fn derive<S: Sink>(&self, _: &Index, _: &mut State, s: Side, _: &mut S) {
                self.0.borrow_mut().push(s.1);
            }
        }
        let ix = index();
        let mut st = State::default();
        let derive = CollectHeads(std::cell::RefCell::new(Vec::new()));
        assert!(fold(
            &ix,
            &mut st,
            lists,
            side(&[]),
            "test",
            false,
            false,
            out,
            &derive
        ));
        derive.0.into_inner()
    }

    /// A sink with the run that the ground branch of [`drain`] reads, a bound on the
    /// reservations and a switch for the run's bounds, item 1232. It keeps the most it held
    /// and what it held at each derivation of a [`Collect`].
    struct GroundSink<'a> {
        run: &'a DlRun,
        cap: usize,
        live: usize,
        go: bool,
        /// the polls answered true before every later one is refused, none for no bound
        allow: Option<usize>,
        polls: std::cell::Cell<usize>,
        peak: usize,
        samples: Vec<usize>,
    }

    impl Sink for GroundSink<'_> {
        fn send(&mut self, _: Ex, _: Concl) {}
        fn me(&mut self, _: Concl) {}
        fn dl(&self) -> &DlRun {
            self.run
        }
        fn reserve_data(&mut self, bytes: usize) -> bool {
            if self.live.saturating_add(bytes) > self.cap {
                return false;
            }
            self.live += bytes;
            self.peak = self.peak.max(self.live);
            true
        }
        fn release_data(&mut self, bytes: usize) {
            self.live = self.live.saturating_sub(bytes);
        }
        fn admit_dl(&mut self, bytes: usize) -> bool {
            self.reserve_data(bytes)
        }
        fn commit_dl(&mut self, admitted: usize, kept: usize) {
            self.live = self.live.saturating_sub(admitted.saturating_sub(kept));
        }
        // a [`Collect`] reports each derivation here
        fn worked(&mut self, _: usize) {
            self.samples.push(self.live);
        }
        fn go_on(&self) -> bool {
            let n = self.polls.get() + 1;
            self.polls.set(n);
            self.go && self.allow.is_none_or(|a| n <= a)
        }
    }

    impl GroundSink<'_> {
        fn new(run: &DlRun) -> GroundSink<'_> {
            GroundSink {
                run,
                cap: usize::MAX,
                live: 0,
                go: true,
                allow: None,
                polls: Default::default(),
                peak: 0,
                samples: Vec::new(),
            }
        }
    }

    /// Collects the sides a product derives, in order, and reports each to the sink's
    /// [`Sink::worked`] so that a [`GroundSink`] notes what it holds then.
    struct Collect(std::cell::RefCell<Vec<Side>>);

    impl Deriver for Collect {
        fn derive<S: Sink>(&self, _: &Index, _: &mut State, s: Side, out: &mut S) {
            self.0.borrow_mut().push(s);
            out.worked(0);
        }
    }

    /// [`least`] keeps the sides that contain no side with fewer literals, in their order,
    /// and keeps two sides of one length that differ (item 1232).
    #[test]
    fn least_keeps_the_sides_that_contain_no_smaller_side() {
        let mut l = vec![
            side(&[1, 3]),
            side(&[1]),
            side(&[2, 3]),
            side(&[1, 2]),
            side(&[2, 4]),
        ];
        assert!(least(&mut l, &mut |_| true));
        assert_eq!(l, vec![side(&[1]), side(&[2, 3]), side(&[2, 4])]);
        // a body literal counts as a literal of the side
        let mut l = vec![(vec![Lit::x(5)], vec![Lit::x(1)]), side(&[1])];
        assert!(least(&mut l, &mut |_| true));
        assert_eq!(l, vec![side(&[1])]);
    }

    /// A read that answers false stops [`least`], which leaves the list as it was.
    #[test]
    fn least_stops_on_a_false_read_and_keeps_the_list() {
        let mut l = vec![side(&[1, 3]), side(&[1])];
        let before = l.clone();
        let mut reads = 0;
        assert!(!least(&mut l, &mut |_| {
            reads += 1;
            false
        }));
        assert_eq!(reads, 1);
        assert_eq!(l, before);
    }

    /// Drains one ground product of `lists` through a [`Collect`] and gives what it derived.
    fn drained(lists: Vec<Vec<Side>>, prune: bool) -> Vec<Side> {
        let ix = index();
        let run = DlRun::new(false, Default::default());
        let mut sink = GroundSink::new(&run);
        let mut st = State::default();
        let mut found = Found::default();
        found.ground_products(lists, side(&[]));
        let derive = Collect(std::cell::RefCell::new(Vec::new()));
        with_ground_prune_override(prune, || {
            drain_with(&ix, &mut st, found, &mut sink, &derive)
        });
        assert!(!st.interrupted);
        derive.0.into_inner()
    }

    /// Compare the least choices with the full product (item 1232).
    #[test]
    fn a_ground_product_derives_only_its_least_choices() {
        let lists = || vec![vec![side(&[1]), side(&[2])], vec![side(&[1]), side(&[3])]];
        assert_eq!(drained(lists(), true), vec![side(&[1]), side(&[2, 3])]);
        assert_eq!(
            drained(lists(), false),
            vec![side(&[1]), side(&[1, 3]), side(&[1, 2]), side(&[2, 3])]
        );
    }

    /// Sides `{i}` for `i` in `from..to`, none of which contains another.
    fn singles(from: Ex, to: Ex) -> Vec<Side> {
        (from..to).map(|a| side(&[a])).collect()
    }

    /// The comparisons of [`derive_least`] poll the run's bounds, and a run past them
    /// derives none of the choices and leaves the context open.
    #[test]
    fn the_least_choices_stop_at_the_bounds() {
        let ix = index();
        let run = DlRun::new(false, Default::default());
        let mut sink = GroundSink::new(&run);
        sink.go = false;
        let mut st = State::default();
        let _ = ds(&mut st);
        // 400 sides make 79,800 comparisons, past the reads between two polls
        let mut held = singles(1, 401);
        let mut lits = held
            .iter()
            .map(|s| s.1.capacity() * std::mem::size_of::<Lit>())
            .sum();
        let derive = Collect(std::cell::RefCell::new(Vec::new()));
        let mut guard = Guard::new(&mut sink);
        assert!(!derive_least(
            &ix, &mut st, &mut held, &mut lits, 0, false, "test", false, &mut guard, &derive
        ));
        drop(guard);
        assert!(derive.0.borrow().is_empty());
        assert!(st.interrupted);
        assert!(dl(&st).is_some_and(|x| x.store.interrupted));
        // the same sides within the bounds are all derived
        let mut sink = GroundSink::new(&run);
        let mut st = State::default();
        let mut held = singles(1, 401);
        let mut lits = 0;
        let derive = Collect(std::cell::RefCell::new(Vec::new()));
        let mut guard = Guard::new(&mut sink);
        assert!(derive_least(
            &ix, &mut st, &mut held, &mut lits, 0, false, "test", false, &mut guard, &derive
        ));
        drop(guard);
        assert_eq!(derive.0.borrow().len(), 400);
        assert_eq!(sink.live, 0);
    }

    /// The order and flags of [`derive_least`]'s comparison are charged before they are
    /// made, so a budget that cannot hold them derives none of the choices and leaves the
    /// context open, while one that holds them derives the least.
    #[test]
    fn the_least_choices_charge_their_comparison_first() {
        let ix = index();
        let run = DlRun::new(false, Default::default());
        let held = || vec![side(&[1, 2]), side(&[1]), side(&[3])];
        // the order and the stable sort's buffer, and a flag of each side
        let scratch = 3 * 2 * std::mem::size_of::<(usize, u64, u64)>() + 3;
        for (cap, ok) in [(scratch - 1, false), (scratch, true)] {
            let mut sink = GroundSink::new(&run);
            let mut st = State::default();
            let _ = ds(&mut st);
            let mut h = held();
            h.shrink_to_fit();
            // the sides' vectors are held by the caller's charge, which `live` gives, so the
            // test charges only the comparison against the cap
            let held_bytes = h.capacity() * std::mem::size_of::<Side>();
            sink.cap = cap + held_bytes;
            let mut lits = 0;
            let derive = Collect(std::cell::RefCell::new(Vec::new()));
            let mut guard = Guard::new(&mut sink);
            assert_eq!(
                derive_least(
                    &ix, &mut st, &mut h, &mut lits, 0, false, "test", false, &mut guard, &derive
                ),
                ok,
                "cap {cap}"
            );
            drop(guard);
            let got = derive.0.into_inner();
            if ok {
                assert_eq!(got, vec![side(&[1]), side(&[3])]);
            } else {
                assert!(got.is_empty());
                assert!(st.interrupted);
            }
        }
    }

    /// The bytes a side's vectors hold, as the ground branch of [`drain`] charges them.
    fn side_lits(s: &Side) -> usize {
        (s.0.capacity() + s.1.capacity()) * std::mem::size_of::<Lit>()
    }

    /// [`derive_least`] polls the run's bounds while it reads the sides for their
    /// signatures, so that two wide sides stop the run before the first comparison.
    #[test]
    fn the_least_choices_poll_before_their_first_comparison() {
        let ix = index();
        let run = DlRun::new(false, Default::default());
        // two sides of one length that share no literal, whose literals together pass the
        // reads between two polls
        let wide = || {
            let w = PRODUCT_POLL * WORK_READS / 2 + 64;
            let a: Vec<Ex> = (1..=w as Ex).collect();
            let b: Vec<Ex> = (w as Ex + 1..=2 * w as Ex).collect();
            vec![side(&a), side(&b)]
        };
        for go in [false, true] {
            let mut sink = GroundSink::new(&run);
            sink.go = go;
            let mut st = State::default();
            let _ = ds(&mut st);
            let mut held = wide();
            let mut lits = held.iter().map(side_lits).sum();
            let derive = Collect(std::cell::RefCell::new(Vec::new()));
            let mut guard = Guard::new(&mut sink);
            assert_eq!(
                derive_least(
                    &ix, &mut st, &mut held, &mut lits, 0, false, "test", false, &mut guard,
                    &derive
                ),
                go,
                "go {go}"
            );
            drop(guard);
            assert_eq!(derive.0.borrow().len(), if go { 2 } else { 0 }, "go {go}");
            assert_eq!(st.interrupted, !go, "go {go}");
        }
    }

    /// [`derive_least`] checks the run's bounds within the signature of one side wider than
    /// several checks, so that a run that one check lets on and the next stops ends there,
    /// before any comparison or derivation, and within the bounds both sides are derived
    /// (item 1232).
    #[test]
    fn the_least_choices_poll_inside_one_wide_side() {
        let ix = index();
        let run = DlRun::new(false, Default::default());
        // 9,000 literals, past eight checks, and a side that the first literal of the
        // wide one already tells apart
        let wide: Vec<Ex> = (1..=9000).collect();
        for allow in [None, Some(1)] {
            let mut sink = GroundSink::new(&run);
            sink.allow = allow;
            let mut st = State::default();
            let _ = ds(&mut st);
            let mut held = vec![side(&wide), side(&[0])];
            let mut lits = held.iter().map(side_lits).sum();
            let derive = Collect(std::cell::RefCell::new(Vec::new()));
            let mut guard = Guard::new(&mut sink);
            let went = derive_least(
                &ix, &mut st, &mut held, &mut lits, 0, false, "test", false, &mut guard, &derive,
            );
            drop(guard);
            assert_eq!(went, allow.is_none(), "allow {allow:?}");
            assert_eq!(st.interrupted, allow.is_some(), "allow {allow:?}");
            if allow.is_some() {
                assert!(derive.0.borrow().is_empty());
                assert_eq!(sink.polls.get(), 2);
            } else {
                assert_eq!(derive.0.borrow().len(), 2);
                assert!(sink.polls.get() >= 8, "{} polls", sink.polls.get());
            }
        }
    }

    /// Sides `{shared prefix of 64 + i % 64 literals, u_i}` for `i` below `n`, where `u_i` is
    /// greater than every shared literal, so that none contains another although the
    /// signatures of most pass and each subset test scans the shorter prefix.
    fn nested(n: usize) -> Vec<Side> {
        (0..n)
            .map(|i| {
                let mut h: Vec<Ex> = (1..=(64 + i % 64) as Ex).collect();
                h.push(1000 + i as Ex);
                side(&h)
            })
            .collect()
    }

    /// Approximate timing of one ground product whose waiting buffer is full of choices that
    /// contain none of each other, with pruning on and off in the order A, B, B, A, for item
    /// 1232's record. It derives through [`Collect`], which costs nothing, and through
    /// [`ContextDerive`], the context's own derivation into its store. Run it with
    /// `--release --ignored --nocapture`.
    #[test]
    #[ignore]
    fn time_a_full_wait_of_incomparable_choices() {
        let ix = index();
        let rooted = rooted_index();
        let rounds = 5;
        for (shape, sides) in [
            ("singles", singles(1, GROUND_PRUNE as Ex + 1)),
            ("nested", nested(GROUND_PRUNE)),
        ] {
            assert_eq!(sides.len(), GROUND_PRUNE);
            for deriver in ["collect", "derive"] {
                for round in 0..rounds {
                    for prune in [true, false, false, true] {
                        let run = DlRun::new(false, Default::default());
                        let mut sink = GroundSink::new(&run);
                        let mut st = State::default();
                        let _ = ds(&mut st);
                        let mut found = Found::default();
                        found.ground_products(vec![sides.clone()], side(&[]));
                        let derive = Collect(std::cell::RefCell::new(Vec::new()));
                        let t = std::time::Instant::now();
                        with_ground_prune_override(prune, || {
                            if deriver == "collect" {
                                drain_with(&ix, &mut st, found, &mut sink, &derive);
                            } else {
                                drain_with(&rooted, &mut st, found, &mut sink, &ContextDerive);
                            }
                        });
                        let ms = t.elapsed().as_secs_f64() * 1000.0;
                        assert!(!st.interrupted);
                        let got = if deriver == "collect" {
                            derive.0.borrow().len()
                        } else {
                            // a choice of one literal is a unit, which the context keeps
                            // as a subsumer, and a wider one a stored clause
                            dl(&st).map_or(0, |x| x.store.clauses.len()) + st.subs.len()
                        };
                        println!(
                            "GROUNDBENCH\t{shape}\t{deriver}\t{round}\t{}\t{ms:.3}\t{}\t{got}",
                            if prune { "A" } else { "B" },
                            sink.peak
                        );
                    }
                }
            }
        }
    }

    /// [`derive_least`] gives back the comparison's scratch once the comparison ends and each
    /// side's payload once it is derived, and keeps charged what the product still holds:
    /// what the caller says is live, the buffer and the payload of the sides still to derive
    /// (item 1232).
    #[test]
    fn the_least_choices_release_what_they_no_longer_hold() {
        const KEEP: usize = std::mem::size_of::<(usize, u64, u64)>();
        let ix = index();
        let run = DlRun::new(false, Default::default());
        let mut sink = GroundSink::new(&run);
        let mut st = State::default();
        let _ = ds(&mut st);
        let mut held = vec![side(&[1, 2]), side(&[1]), side(&[3]), side(&[4])];
        held.shrink_to_fit();
        let buffer = held.capacity() * std::mem::size_of::<Side>();
        let mut lits = held.iter().map(side_lits).sum();
        let kept: Vec<usize> = [1, 2, 3].map(|i| side_lits(&held[i])).to_vec();
        let n = held.len();
        let scratch = n * 2 * KEEP + n;
        let live = 1000;
        let derive = Collect(std::cell::RefCell::new(Vec::new()));
        let mut guard = Guard::new(&mut sink);
        assert!(derive_least(
            &ix, &mut st, &mut held, &mut lits, live, false, "test", false, &mut guard, &derive
        ));
        // the caller's live bytes stay charged, and the buffer and payload go
        assert_eq!(guard.bytes(), live);
        drop(guard);
        assert_eq!(
            derive.0.into_inner(),
            vec![side(&[1]), side(&[3]), side(&[4])]
        );
        assert_eq!(sink.samples.len(), 3);
        assert!(
            sink.samples[0] + scratch <= sink.peak,
            "{:?} peak {}",
            sink.samples,
            sink.peak
        );
        for (k, &got) in sink.samples.iter().enumerate() {
            let still = live + buffer + kept[k..].iter().sum::<usize>();
            assert!(got >= still, "derivation {k}: {got} < {still}");
        }
        assert!(sink.samples[2] < sink.samples[0], "{:?}", sink.samples);
    }

    /// A ground product of 4,097 fresh choices that contain one another nowhere derives
    /// every choice in order: the first 4,096 wait and the last comes after them. Once the
    /// waiting choices are derived the product gives back their buffer (item 1232).
    #[test]
    fn a_ground_product_past_the_wait_derives_every_choice_in_order() {
        let ix = index();
        let run = DlRun::new(false, Default::default());
        let mut sink = GroundSink::new(&run);
        let mut st = State::default();
        let mut found = Found::default();
        let n = GROUND_PRUNE as Ex + 1;
        found.ground_products(vec![singles(1, n + 1)], side(&[]));
        let derive = Collect(std::cell::RefCell::new(Vec::new()));
        with_ground_prune_override(true, || drain_with(&ix, &mut st, found, &mut sink, &derive));
        assert!(!st.interrupted);
        assert_eq!(derive.0.into_inner(), singles(1, n + 1));
        assert_eq!(sink.samples.len(), n as usize);
        let last = sink.samples[GROUND_PRUNE];
        let buffer = GROUND_PRUNE * std::mem::size_of::<Side>();
        assert!(
            last + buffer <= sink.peak,
            "last {last} buffer {buffer} peak {}",
            sink.peak
        );
        // the record of the 4,097 choices stays charged
        assert!(
            last >= n as usize * std::mem::size_of::<Lit>(),
            "last {last}"
        );
        assert_eq!(sink.live, 0);
    }

    /// An index whose run has the root, so that a hypothetical successor with the empty core
    /// promotes.
    fn rooted_index() -> Index {
        let mut it = super::super::index::Interner::new();
        let mut ax = super::super::index::Axioms::default();
        let dl = super::super::dl_norm::DlAx {
            root: Some(it.fresh_class()),
            ..Default::default()
        };
        ax.dl = Some(Box::new(dl));
        Index::build(&ax, &mut it, None, &|| false).unwrap()
    }

    #[test]
    fn a_self_loop_probe_stops_at_the_work_bound() {
        use super::super::dl_root::tests::{Sig, probe_ix};

        let mut sig = Sig::new();
        let mut st = State::default();
        for i in 0..=METER_CHECK {
            st.subs.insert(sig.class(&format!("C{i}")));
        }
        let (ix, _) = probe_ix(sig);
        let mut out = Charges {
            limit: Some(0),
            ..Default::default()
        };
        let hit = has_card_self(&ix, &Default::default(), &st, &mut Guard::new(&mut out));
        assert_eq!(hit, None);
        assert_eq!(out.work, METER_CHECK / WORK_READS);
    }

    #[test]
    fn rooted_cardinality_triggers_follow_named_witnesses() {
        use super::super::dl_card::CardIx;
        use super::super::index::{Axioms, Interner};
        use crate::model::NamedIndividual;
        use RTerm::{C, X};

        let mut it = Interner::new();
        let n = it.nominal(&NamedIndividual::new("urn:t:a"));
        let r = it.role(super::super::index::RoleName::Object(
            crate::model::ObjectProperty::new("urn:t:r"),
        ));
        let e = it.node(Node::Exist(r, n));
        let ax = Axioms {
            dl: Some(Box::new(super::super::dl_norm::DlAx {
                root: Some(it.fresh_class()),
                ..Default::default()
            })),
            ..Default::default()
        };
        let ix = Index::build(&ax, &mut it, None, &|| false).unwrap();
        let Node::Nominal(a) = ix.head(n).node else {
            unreachable!()
        };
        let b = a + 1;
        let mut card = CardIx::default();
        card.tracked_roles.insert(r);
        card.filler_disj_tags.insert_single(n, 0, 0);
        let run = DlRun::new(false, Default::default());
        let mut sink = GroundSink::new(&run);
        sink.cap = 0;
        let mut guard = Guard::new(&mut sink);
        let meter = Meter::new(Bill::Work);
        let mut st = State::default();
        let mut hit =
            |st: &State, v| card_unit_trigger(&ix, &card, st, v, &meter, &mut guard).unwrap();
        let tag = XLit::Atom(n, C(a));
        let edge = XLit::Role(r, X, C(b));
        let ne = XLit::Ne(C(a), C(b));
        assert!(!hit(&st, tag));
        assert!(hit(&st, edge));
        assert!(!hit(&st, XLit::Role(r, C(a), C(b))));
        assert!(!hit(&st, XLit::Eq(C(a), C(b))));
        st.subs.insert(e);
        assert!(hit(&st, tag));
        assert!(!hit(&st, ne));
        let Made::Lit(l) = run.lits.lit(edge, |r| dix(&ix).inv(&ix, r)) else {
            unreachable!()
        };
        ds(&mut st).store.add(Clause::new(vec![], vec![l])).unwrap();
        assert!(hit(&st, XLit::Atom(n, C(b))));
        assert!(!hit(&st, XLit::Atom(TOP, C(b))));
        assert!(hit(&st, ne));
    }

    /// Drains a ground product of `lists` in `st` under a cap on the reservations, and
    /// gives what it derived, whether it went on and the most the sink held.
    fn drained_in(
        ix: &Index,
        st: &mut State,
        lists: Vec<Vec<Side>>,
        prune: bool,
        cap: usize,
    ) -> (Vec<Side>, bool, usize) {
        let run = DlRun::new(false, Default::default());
        let mut sink = GroundSink::new(&run);
        sink.cap = cap;
        let mut found = Found::default();
        found.ground_products(lists, side(&[]));
        let derive = Collect(std::cell::RefCell::new(Vec::new()));
        with_ground_prune_override(prune, || drain_with(ix, st, found, &mut sink, &derive));
        assert_eq!(sink.live, 0);
        (derive.0.into_inner(), !st.interrupted, sink.peak)
    }

    /// A context that promotes derives every fresh choice of a ground product as it makes
    /// them, so a cap that holds the streaming product holds it there, while a context that
    /// does not promote waits on its choices and the same cap stops it (item 1232).
    #[test]
    fn a_promoting_context_streams_its_ground_choices() {
        let ix = rooted_index();
        assert!(dix(&ix).root.is_some());
        let lists = || {
            vec![
                vec![side(&[1]), side(&[2])],
                vec![side(&[1]), side(&[3])],
                vec![side(&[4]), side(&[5])],
            ]
        };
        let all = |st: &mut State| drained_in(&ix, st, lists(), false, usize::MAX);
        let (every, ok, peak) = all(&mut State::default());
        assert!(ok);
        assert_eq!(every.len(), 8);
        let promoting = || {
            let mut st = State::default();
            ds(&mut st).empty_core = true;
            st
        };
        assert!(promotes(dix(&ix), &promoting()));
        // the promoting context derives every choice, the dominated ones too, under the
        // streaming product's peak
        let (got, ok, _) = drained_in(&ix, &mut promoting(), lists(), true, peak);
        assert!(ok);
        assert_eq!(got, every);
        // the context that does not promote prunes, and needs more than that peak
        let mut st = State::default();
        let _ = ds(&mut st);
        let (_, ok, _) = drained_in(&ix, &mut st, lists(), true, peak);
        assert!(!ok);
        let mut st = State::default();
        let _ = ds(&mut st);
        let (least, ok, _) = drained_in(&ix, &mut st, lists(), true, usize::MAX);
        assert!(ok);
        assert!(least.len() < every.len(), "{least:?}");
    }

    /// A product derives only the least unions of one premise from each list (item 969).
    #[test]
    fn a_product_derives_its_least_unions() {
        let lists = vec![
            vec![side(&[1]), side(&[1, 2])],
            vec![side(&[2]), side(&[3])],
        ];
        let mut out = Charges::default();
        let got = folded(&lists, &mut out);
        let want: Vec<Vec<Lit>> = vec![side(&[1, 2]).1, side(&[1, 3]).1];
        assert_eq!(got, want);
        assert_eq!(out.work, 0);
    }

    /// Item 712: a product whose lists each hold one premise derives once the union of its
    /// base and premises, sorted and without repeats, as [`fold`]'s steps do. It counts one
    /// choice for each list and one for its conclusion, and it releases what it charged,
    /// also when a budget too small for the union stops it before it derives.
    #[test]
    fn a_product_of_single_premises_derives_their_union() {
        let lit = |a: Ex| Lit::x(a);
        let lists = vec![
            vec![(vec![lit(9)], vec![lit(3), lit(1)])],
            vec![side(&[2, 3])],
            vec![(vec![lit(9), lit(8)], vec![lit(5)])],
        ];
        struct Collect(std::cell::RefCell<Vec<Side>>);
        impl Deriver for Collect {
            fn derive<S: Sink>(&self, _: &Index, _: &mut State, s: Side, _: &mut S) {
                self.0.borrow_mut().push(s);
            }
        }
        let ix = index();
        let mut st = State::default();
        let derive = Collect(std::cell::RefCell::new(Vec::new()));
        let mut out = Charges::default();
        let base = (vec![lit(7)], vec![lit(4)]);
        assert!(fold(
            &ix, &mut st, &lists, base, "test", false, false, &mut out, &derive
        ));
        let got = derive.0.into_inner();
        let want = (
            vec![lit(7), lit(8), lit(9)],
            vec![lit(1), lit(2), lit(3), lit(4), lit(5)],
        );
        assert_eq!(got, vec![want]);
        assert_eq!(st.dl_choices as usize, lists.len() + 1);
        assert!(out.reserved > 0);
        assert_eq!(out.reserved, out.released);
        // the general steps give the same conclusion when one list holds the premise twice
        let mut twice = lists.clone();
        let again = twice[1][0].clone();
        twice[1].push(again);
        let mut out = Charges::default();
        let derive = Collect(std::cell::RefCell::new(Vec::new()));
        assert!(fold(
            &ix,
            &mut State::default(),
            &twice,
            (vec![lit(7)], vec![lit(4)]),
            "test",
            false,
            false,
            &mut out,
            &derive
        ));
        assert_eq!(derive.0.into_inner(), got);
        // a budget below the union's bytes stops the product with nothing derived
        let mut st = State::default();
        let mut out = Charges {
            budget: Some(16),
            ..Charges::default()
        };
        let derive = Collect(std::cell::RefCell::new(Vec::new()));
        assert!(!fold(
            &ix,
            &mut st,
            &lists,
            (vec![lit(7)], vec![lit(4)]),
            "test",
            false,
            false,
            &mut out,
            &derive
        ));
        assert!(derive.0.into_inner().is_empty());
        assert_eq!(out.reserved, out.released);
    }

    /// Item 712: a product of single premises whose later premises repeat the literals of
    /// the first takes [`fold`]'s steps, which remove the repeats after every list, so a
    /// budget that those steps fit in derives its conclusion. Growing the base by all 64
    /// premises of 64 literals before removing repeats would ask for 32 KiB.
    #[test]
    fn a_product_of_repeated_single_premises_fits_the_steps_budget() {
        let lits: Vec<Ex> = (1..=64).collect();
        let lists: Vec<Vec<Side>> = (0..64).map(|_| vec![side(&lits)]).collect();
        assert!(!single_fits(&lists));
        let mut out = Charges {
            budget: Some(8 * 1024),
            ..Charges::default()
        };
        let got = folded(&lists, &mut out);
        assert_eq!(got, vec![side(&lits).1]);
        assert_eq!(out.reserved, out.released);
    }

    /// Item 712: a product of single premises whose first premise repeats the base delivers
    /// its conclusion in buffers of the union's length, as [`fold`]'s steps do, so that a
    /// deriver that stores it within a budget that fits those steps also fits the fast
    /// fold. The base and the first premise hold the same 256 literals and the second
    /// premise none, and the deriver asks for 12 KiB under a 15 KiB budget, which the
    /// buffers grown for 512 literals would pass.
    #[test]
    fn a_product_of_single_premises_delivers_its_union_without_repeats() {
        struct Store12(std::cell::Cell<Option<bool>>);
        impl Deriver for Store12 {
            fn derive<S: Sink>(&self, _: &Index, _: &mut State, s: Side, out: &mut S) {
                assert_eq!(s.1.len(), 256);
                let ok = out.admit_data(12 * 1024);
                if ok {
                    out.release_data(12 * 1024);
                }
                self.0.set(Some(ok));
            }
        }
        let ix = index();
        let lits: Vec<Ex> = (1..=256).collect();
        let fast = vec![vec![side(&lits)], vec![side(&[])]];
        // a second copy of the empty premise keeps the same product on fold's steps
        let general = vec![vec![side(&lits)], vec![side(&[]), side(&[])]];
        assert!(single_fits(&fast));
        assert!(!single_fits(&general));
        for (case, lists) in [("fast", &fast), ("general", &general)] {
            let mut out = Charges {
                budget: Some(15 * 1024),
                ..Charges::default()
            };
            let derive = Store12(std::cell::Cell::new(None));
            assert!(
                fold(
                    &ix,
                    &mut State::default(),
                    lists,
                    side(&lits),
                    "test",
                    false,
                    false,
                    &mut out,
                    &derive
                ),
                "{case}"
            );
            assert_eq!(derive.0.get(), Some(true), "{case}: the deriver's charge");
            assert_eq!(out.reserved, out.released, "{case}");
        }
    }

    /// Item 712: a product of single premises without literals charges its entry as
    /// [`fold`]'s entry does, so that a run past its bound before the product's next check
    /// of the bounds stops at the product instead of deriving its empty conclusion.
    #[test]
    fn an_empty_single_product_meets_the_bound_at_entry() {
        struct Count(std::cell::Cell<usize>);
        impl Deriver for Count {
            fn derive<S: Sink>(&self, _: &Index, _: &mut State, _: Side, _: &mut S) {
                self.0.set(self.0.get() + 1);
            }
        }
        let ix = index();
        let lists = vec![vec![(Vec::new(), Vec::new())]];
        assert!(single_fits(&lists));
        let mut st = State::default();
        let derive = Count(std::cell::Cell::new(0));
        let mut out = Charges {
            limit: Some(0),
            work: 1,
            ..Charges::default()
        };
        assert!(!fold(
            &ix,
            &mut st,
            &lists,
            (Vec::new(), Vec::new()),
            "test",
            false,
            false,
            &mut out,
            &derive
        ));
        assert_eq!(derive.0.get(), 0, "the empty conclusion was derived");
        assert!(st.interrupted);
        assert_eq!(out.reserved, out.released);
    }

    /// A sink that admits every reservation, answers `go_on` with `go`, and answers
    /// `stopped` true from its `stop_at`-th question on.
    #[derive(Default)]
    struct Gate {
        reserved: usize,
        released: usize,
        go: bool,
        stop_at: Option<usize>,
        asked: std::cell::Cell<usize>,
    }

    impl Sink for Gate {
        fn send(&mut self, _: Ex, _: Concl) {}
        fn me(&mut self, _: Concl) {}
        fn reserve_data(&mut self, bytes: usize) -> bool {
            self.reserved += bytes;
            true
        }
        fn release_data(&mut self, bytes: usize) {
            self.released += bytes;
        }
        fn go_on(&self) -> bool {
            self.go
        }
        fn stopped(&self) -> bool {
            let n = self.asked.get() + 1;
            self.asked.set(n);
            self.stop_at.is_some_and(|k| n >= k)
        }
    }

    /// Item 712: [`fold_single`] stops between its lists when a check of the bounds at
    /// [`PRODUCT_POLL`] choices refuses, or when the run is stopped, without deriving, with
    /// the context marked interrupted and its charge released.
    #[test]
    fn a_product_of_single_premises_stops_between_its_lists() {
        struct Count(std::cell::Cell<usize>);
        impl Deriver for Count {
            fn derive<S: Sink>(&self, _: &Index, _: &mut State, _: Side, _: &mut S) {
                self.0.set(self.0.get() + 1);
            }
        }
        let ix = index();
        let lists = vec![vec![side(&[1])], vec![side(&[2])]];
        assert!(single_fits(&lists));
        // the first list's choice reaches the poll, which refuses
        let polled = Gate::default();
        // the run stops before the second list, below the poll interval
        let stopped = Gate {
            go: true,
            stop_at: Some(2),
            ..Gate::default()
        };
        for (case, mut out, choices) in [("poll", polled, PRODUCT_POLL - 1), ("stop", stopped, 0)] {
            let mut st = State {
                dl_choices: choices as _,
                ..State::default()
            };
            let derive = Count(std::cell::Cell::new(0));
            assert!(
                !fold(
                    &ix,
                    &mut st,
                    &lists,
                    side(&[]),
                    "test",
                    false,
                    false,
                    &mut out,
                    &derive
                ),
                "{case}"
            );
            assert_eq!(derive.0.get(), 0, "{case}: derived");
            assert!(st.interrupted, "{case}");
            assert!(out.reserved > 0, "{case}");
            assert_eq!(out.reserved, out.released, "{case}");
        }
    }

    /// The unions of a wide product's steps before the last count as derived conclusions
    /// for the run's bound once they pass [`FOLD_PRUNE`], so that a bounded run does not
    /// build them unbounded.
    #[test]
    fn a_wide_product_counts_the_unions_of_its_steps() {
        // fourteen lists of two premises each give 2^14 - 2 unions before the last step
        let lists: Vec<Vec<Side>> = (0..14)
            .map(|k| vec![side(&[2 * k + 1]), side(&[2 * k + 2])])
            .collect();
        let mut out = Charges::default();
        let got = folded(&lists, &mut out);
        assert_eq!(got.len(), 1 << 14);
        let built: usize = (1..14).map(|k| 1usize << k).sum();
        assert_eq!(out.work, built - FOLD_PRUNE);
    }

    /// Buffered and streaming stages both emit equal-size unions once, in
    /// first-occurrence order.
    #[test]
    fn a_product_preserves_first_occurrence_order() {
        for width in [FOLD_PRUNE - 2, FOLD_PRUNE + 2] {
            let ordered: Vec<Side> = (1..=width as Ex).rev().map(|lit| side(&[lit])).collect();
            let mut choices = ordered.clone();
            choices.insert(FOLD_PRUNE - 3, ordered[5].clone());
            choices.push(ordered[0].clone());
            let mut out = Charges::default();
            let got = folded(&[choices], &mut out);
            assert_eq!(got, ordered.into_iter().map(|s| s.1).collect::<Vec<_>>());
            assert_eq!(out.reserved, out.released);
        }
    }

    /// A last step of more than [`FOLD_PRUNE`] unions derives them as it makes them, each
    /// counted, so that a run with a bound on its derived conclusions stops it within the
    /// bound instead of building every union first.
    #[test]
    fn a_wide_last_step_stops_at_the_bound() {
        let ix = index();
        let mut st = State::default();
        let wide = |from: Ex| (from..from + 4096).map(|a| side(&[a])).collect::<Vec<_>>();
        let lists = vec![wide(1), wide(10_000)];
        let mut out = Charges {
            limit: Some(20_000),
            ..Charges::default()
        };
        struct CountWorked(std::cell::Cell<usize>);
        impl Deriver for CountWorked {
            fn derive<S: Sink>(&self, _: &Index, _: &mut State, _: Side, out: &mut S) {
                self.0.set(self.0.get() + 1);
                out.worked(1);
            }
        }
        let derive = CountWorked(std::cell::Cell::new(0));
        assert!(!fold(
            &ix,
            &mut st,
            &lists,
            side(&[]),
            "test",
            false,
            false,
            &mut out,
            &derive
        ));
        let made = derive.0;
        assert!(
            made.get() <= 20_000 + PRODUCT_POLL + FOLD_PRUNE,
            "{}",
            made.get()
        );
        // the unions it built and charged are those it derived, not the 16.7 million of
        // the whole step
        assert!(out.reserved < 16 << 20, "{}", out.reserved);
    }

    /// A last step of more than [`FOLD_PRUNE`] unions that turns to deriving them as it
    /// makes them checks the bounds after every [`PRODUCT_POLL`] unions it derives, the
    /// 4,096 it held when it turned among them, so that a stop of the run ends the step
    /// within a check's unions (roadmap items 1260 and 1291).
    #[test]
    fn a_streamed_last_step_checks_the_bounds_between_its_unions() {
        use std::cell::Cell;
        struct Gap<'a> {
            since: &'a Cell<usize>,
            most: &'a Cell<usize>,
            checks: &'a Cell<usize>,
        }
        impl Sink for Gap<'_> {
            fn send(&mut self, _: Ex, _: Concl) {}
            fn me(&mut self, _: Concl) {}
            fn commit_dl(&mut self, _: usize, _: usize) {}
            fn worked(&mut self, _: usize) {}
            fn go_on(&self) -> bool {
                self.most.set(self.most.get().max(self.since.get()));
                self.since.set(0);
                self.checks.set(self.checks.get() + 1);
                true
            }
        }
        struct Count<'a>(&'a Cell<usize>, &'a Cell<usize>);
        impl Deriver for Count<'_> {
            fn derive<S: Sink>(&self, _: &Index, _: &mut State, _: Side, _: &mut S) {
                self.0.set(self.0.get() + 1);
                self.1.set(self.1.get() + 1);
            }
        }
        let ix = index();
        let mut st = State::default();
        let (since, most, checks, derived) =
            (Cell::new(0), Cell::new(0), Cell::new(0), Cell::new(0));
        let mut out = Gap {
            since: &since,
            most: &most,
            checks: &checks,
        };
        const N: Ex = 6000;
        let lists = vec![(1..=N).map(|a| side(&[a])).collect::<Vec<_>>()];
        assert!(fold(
            &ix,
            &mut st,
            &lists,
            side(&[]),
            "test",
            false,
            false,
            &mut out,
            &Count(&since, &derived)
        ));
        assert_eq!(derived.get(), N as usize);
        let most = most.get().max(since.get());
        assert!(
            most <= PRODUCT_POLL + 1,
            "{most} unions derived between two checks, {} checks",
            checks.get()
        );
    }

    #[test]
    fn zero_list_tautology_checks_stop_and_polls_choices() {
        struct RunSink<'a> {
            run: &'a DlRun,
            work: usize,
            is_stopped: bool,
            allow_go_on: bool,
        }
        impl Sink for RunSink<'_> {
            fn send(&mut self, _: Ex, _: Concl) {}
            fn me(&mut self, _: Concl) {}
            fn worked(&mut self, n: usize) {
                self.work += n;
            }
            fn stopped(&self) -> bool {
                self.is_stopped
            }
            fn go_on(&self) -> bool {
                self.allow_go_on
            }
            fn dl(&self) -> &DlRun {
                self.run
            }
        }
        let mut it = super::super::index::Interner::new();
        let a = it.class(&crate::model::Class::new("urn:test:A"));
        let root = it.fresh_class();
        let ax = super::super::index::Axioms {
            dl: Some(Box::new(super::super::dl_norm::DlAx {
                root: Some(root),
                ..Default::default()
            })),
            ..Default::default()
        };
        let ix = Index::build(&ax, &mut it, None, &|| false).unwrap();
        let mut run = DlRun::new(false, Default::default());
        run.weight_clause_heads = true;
        let dx = dix(&ix);
        let lit = match run
            .lits
            .lit(XLit::Atom(a, super::super::dl_clause::RTerm::C(0)), |r| {
                dx.inv(&ix, r)
            }) {
            Made::Lit(l) => l,
            _ => panic!("expected an interned literal"),
        };
        let base = (vec![lit], vec![lit]);

        // Polling at PRODUCT_POLL - 1 refuses go_on() and interrupts the store with zero work.
        let mut st = State::default();
        let _ = ds(&mut st);
        st.dl_choices = (PRODUCT_POLL - 1) as u16;
        let mut out = RunSink {
            run: &run,
            work: 0,
            is_stopped: false,
            allow_go_on: false,
        };
        assert!(!fold(
            &ix,
            &mut st,
            &[],
            base.clone(),
            "test",
            true,
            false,
            &mut out,
            &RootDerive
        ));
        assert_eq!(st.dl_choices, 0);
        assert!(st.interrupted);
        assert!(dl(&st).is_some_and(|s| s.store.interrupted));
        assert_eq!(out.work, 0);

        // An already-stopped sink interrupts immediately without advancing work.
        let mut st2 = State::default();
        let _ = ds(&mut st2);
        let mut out2 = RunSink {
            run: &run,
            work: 0,
            is_stopped: true,
            allow_go_on: true,
        };
        assert!(!fold(
            &ix,
            &mut st2,
            &[],
            base,
            "test",
            true,
            false,
            &mut out2,
            &RootDerive
        ));
        assert!(st2.interrupted);
        assert!(dl(&st2).is_some_and(|s| s.store.interrupted));
        assert_eq!(out2.work, 0);
    }

    #[test]
    fn tautology_shadow_leaves_adaptive_root_work_unchanged() {
        struct AdaptiveSink<'a> {
            run: &'a DlRun,
            work: usize,
        }
        impl Sink for AdaptiveSink<'_> {
            fn send(&mut self, _: Ex, _: Concl) {}
            fn me(&mut self, _: Concl) {}
            fn worked(&mut self, n: usize) {
                self.work += n;
                self.run.count(n);
            }
            fn dl(&self) -> &DlRun {
                self.run
            }
        }
        let mut it = super::super::index::Interner::new();
        let a = it.class(&crate::model::Class::new("urn:test:A"));
        let root = it.fresh_class();
        let ax = super::super::index::Axioms {
            dl: Some(Box::new(super::super::dl_norm::DlAx {
                root: Some(root),
                ..Default::default()
            })),
            ..Default::default()
        };
        let ix = Index::build(&ax, &mut it, None, &|| false).unwrap();
        let mut run = DlRun::new(false, Default::default());
        run.weight_clause_heads = true;
        run.enable_adaptive(
            AdaptivePolicy::PROVISIONAL,
            true,
            false,
            AdaptiveMeta::default(),
        );
        let dx = dix(&ix);
        let lit = match run
            .lits
            .lit(XLit::Atom(a, super::super::dl_clause::RTerm::C(0)), |r| {
                dx.inv(&ix, r)
            }) {
            Made::Lit(l) => l,
            _ => panic!("expected an interned literal"),
        };

        let _ = take_tautology_cuts();
        let mut st = State::default();
        let mut out = AdaptiveSink { run: &run, work: 0 };
        // Zero-list tautology path.
        assert!(fold(
            &ix,
            &mut st,
            &[],
            (vec![lit], vec![lit]),
            "test",
            true,
            false,
            &mut out,
            &RootDerive
        ));
        // Non-empty premise-list tautology path.
        assert!(fold(
            &ix,
            &mut st,
            &[vec![(vec![], vec![lit])]],
            (vec![lit], vec![]),
            "test",
            true,
            false,
            &mut out,
            &RootDerive
        ));
        assert_eq!(take_tautology_cuts(), 2);
        assert_eq!(run.root_work(), 0);
        assert_eq!(run.work(), 0);
        assert_eq!(out.work, 0);
    }

    /// A last step that turns to deriving its unions as it makes them releases the
    /// charge of the list it drains, so that the charge follows the unions that live.
    #[test]
    fn a_streamed_last_step_releases_its_drained_list() {
        let ix = index();
        let wide = |n: Ex| vec![(1..=n).map(|a| side(&[a])).collect::<Vec<_>>()];
        let run = |lists: &[Vec<Side>], out: &mut Charges| {
            let mut st = State::default();
            fold(
                &ix,
                &mut st,
                lists,
                side(&[]),
                "test",
                false,
                false,
                out,
                &NoopDerive,
            )
        };
        // Stage 4,097 candidates to use the streaming path, but keep only 2,048
        // distinct unions. The stage holds both copies of each union throughout.
        let mut calibration = wide(2048);
        calibration[0].extend(wide(2048).pop().unwrap());
        calibration[0].push(side(&[1]));
        let mut out = Charges::default();
        assert!(run(&calibration, &mut out));
        let unit = out.reserved / 4096;
        // 6,000 unions hold at most 8,194 copies at once, the two of the 4,097 kept
        // before the step turns to deriving and one of each union after it
        let mut out = Charges {
            budget: Some(9000 * unit),
            ..Charges::default()
        };
        let ok = run(&wide(6000), &mut out);
        assert!(
            ok,
            "the drained list stays charged: unit {unit}, reserved {}, released {}",
            out.reserved, out.released
        );
        assert_eq!(out.reserved, out.released);
    }

    /// A step that ends between two checks of the bounds drops its record from what it
    /// has still to charge, so that the next step's check charges only what lives.
    #[test]
    fn a_step_drops_its_record_from_what_it_has_to_charge() {
        let ix = index();
        let mut st = State::default();
        let four: Vec<Side> = (0..128)
            .map(|k| side(&[4 * k + 1, 4 * k + 2, 4 * k + 3, 4 * k + 4]))
            .collect();
        let lists = vec![four, vec![side(&[])]];
        // the first step's 128 sides of four literals hold 10,240 bytes once its record
        // goes, and the second step's record (hash table + copies), list and prune buffer
        // fit well below the cumulative sum of both steps' records
        let mut out = Charges {
            budget: Some(52_000),
            ..Charges::default()
        };
        assert!(fold(
            &ix,
            &mut st,
            &lists,
            side(&[]),
            "test",
            false,
            false,
            &mut out,
            &NoopDerive
        ));
        assert_eq!(out.reserved, out.released);
    }

    /// A product's sets are charged once they pass the slack, also when the product has
    /// fewer choices than a check of the bounds, and each step releases what it drops, so
    /// that the charge follows the sets that live and ends at zero.
    #[test]
    fn a_product_charges_its_wide_steps_and_releases_what_they_drop() {
        let wide: Vec<Ex> = (10..10 + RECORD_SLACK as Ex).collect();
        // the second list holds its premise twice, which keeps the product on the steps
        // that a product of single premises skips ([`fold_single`])
        let lists = vec![
            vec![side(&wide)],
            vec![side(&[1]), side(&[1])],
            vec![side(&[2])],
        ];
        let mut out = Charges::default();
        let got = folded(&lists, &mut out);
        assert_eq!(got.len(), 1);
        assert!(out.reserved > RECORD_SLACK, "{}", out.reserved);
        assert_eq!(out.reserved, out.released);
        assert!(out.releases > 1, "the steps release nothing before the end");
    }

    /// A context whose minimum waits for the units has work left: a run that stops there
    /// and answers in part must not report the context closed, since the minimum's
    /// witnesses can still make it unsatisfiable.
    #[test]
    fn a_context_with_a_waiting_minimum_is_not_idle() {
        let mut st = DlSt::default();
        assert!(st.is_idle());
        st.pending.push(7);
        assert!(!st.is_idle());
        st.pending.clear();
        assert!(st.is_idle());
    }

    /// Four inferences too wide to make, between two checks of the bound, leave the run
    /// past its bound. Each added a quarter of the count's range before, so that four of
    /// them after four or more conclusions wrapped the count to a small number, and the
    /// run ended as complete without those inferences.
    #[test]
    fn four_inferences_too_wide_leave_the_run_past_its_bound() {
        let run = DlRun::default();
        run.set_work_limit(1000);
        run.work.fetch_add(100, Ordering::Relaxed);
        assert!(!run.over_work());
        for _ in 0..4 {
            run.exhaust();
        }
        assert!(run.over_work());
        assert_eq!(run.work(), 100);
    }

    /// The pruning before item 1011, which searched each literal.
    fn prune_by_search(l: &mut Vec<Side>) {
        if l.len() < 2 {
            return;
        }
        let within = |a: &Side, b: &Side| {
            a.0.iter().all(|x| b.0.contains(x)) && a.1.iter().all(|x| b.1.contains(x))
        };
        l.sort_by_key(|s| s.0.len() + s.1.len());
        let mut keep: Vec<Side> = Vec::with_capacity(l.len());
        for s in l.drain(..) {
            if !keep.iter().any(|k| within(k, &s)) {
                keep.push(s);
            }
        }
        *l = keep;
    }

    #[test]
    fn pruning_keeps_the_sides_that_a_search_of_each_literal_keeps() {
        // sides over few literals, so that many contain others, sorted or not, with
        // repeats and empty halves, and more literals than a signature has bits
        let mut seed = 0x2545_f491_4f6c_dd1du64;
        let mut next = |n: u64| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed % n
        };
        for round in 0..2000 {
            let atoms = if round % 2 == 0 { 6 } else { 90 };
            let lits = |next: &mut dyn FnMut(u64) -> u64| -> Vec<Lit> {
                let n = next(5) as usize;
                let mut v: Vec<Lit> = (0..n).map(|_| Lit::x(next(atoms) as Ex + 2)).collect();
                match next(3) {
                    0 => {
                        v.sort_unstable();
                        v.dedup();
                    }
                    1 => v.sort_unstable(),
                    _ => {}
                }
                v
            };
            let len = next(12) as usize;
            let list: Vec<Side> = (0..len)
                .map(|_| (lits(&mut next), lits(&mut next)))
                .collect();
            let (mut a, mut b) = (list.clone(), list);
            prune(&mut a);
            prune_by_search(&mut b);
            assert_eq!(a, b, "round {round}");
        }
    }

    #[test]
    fn a_product_wider_than_the_limit_is_too_wide() {
        let run = DlRun::default();
        let list = |n: usize| vec![unit(); n];
        let lists = vec![list(3), list(4)];
        assert!(!run.too_wide(&lists), "no limit");
        run.set_width_limit(12);
        assert!(!run.too_wide(&lists));
        run.set_width_limit(11);
        assert!(run.too_wide(&lists));
        // a product whose count passes the range of the count is too wide
        let wide = vec![list(1 << 12); 6];
        run.set_width_limit(usize::MAX);
        assert!(run.too_wide(&wide));
        // a run that starts again has no limit until it is given one
        let mut run = run;
        run.begin_run();
        assert!(!run.too_wide(&lists));
    }

    /// Item 1396: the restrictions that Pred reads for a successor are charged to the bound
    /// on derived conclusions, `WORK_READS` reads to a conclusion, with the remainder
    /// carried in the context, so that scans which derive nothing still pass the bound.
    #[test]
    fn pred_reads_charge_the_work_bound_with_a_carried_remainder() {
        let mut dx = DlIx::default();
        // 11 restrictions reach the successor 10, and two explicit edges do
        dx.by_succ.insert(10, (1..=11).collect());
        // a hypothetical successor reads only its explicit edges
        dx.of_hyp.insert(20, 7);
        dx.by_succ.insert(20, (1..=40).collect());
        let mut st = State::default();
        let x = ds(&mut st);
        x.insert_edge(14, 10);
        x.insert_edge(4, 10);
        x.insert_edge(7, 20);
        assert_eq!(reaching_reads(&dx, &st, 10), 13);
        assert_eq!(reaching_reads(&dx, &st, 20), 1);
        assert_eq!(reaching_reads(&dx, &st, 30), 0);

        let mut sink = Charges::default();
        // 13 reads stay below one conclusion and are carried
        charge_reaching_reads(&dx, &mut st, 10, &mut Guard::new(&mut sink));
        assert_eq!(sink.work, 0);
        assert_eq!(super::dl(&st).unwrap().scan_reads, 13);
        // 13 + 13 = 26 charge one conclusion and carry 10
        charge_reaching_reads(&dx, &mut st, 10, &mut Guard::new(&mut sink));
        assert_eq!(sink.work, 1);
        assert_eq!(super::dl(&st).unwrap().scan_reads, 10);
        // the hypothetical successor's one read is carried with them
        charge_reaching_reads(&dx, &mut st, 20, &mut Guard::new(&mut sink));
        assert_eq!(sink.work, 1);
        assert_eq!(super::dl(&st).unwrap().scan_reads, 11);
        // many scans charge their reads in whole conclusions: 11 + 100 * 13 = 1,311 reads
        for _ in 0..100 {
            charge_reaching_reads(&dx, &mut st, 10, &mut Guard::new(&mut sink));
        }
        assert_eq!(sink.work, 1 + 1_311 / WORK_READS);
        assert_eq!(
            super::dl(&st).unwrap().scan_reads as usize,
            1_311 % WORK_READS
        );
        // a context without Tier D's state has nothing to carry and is charged nothing
        let mut bare = State::default();
        charge_reaching_reads(&dx, &mut bare, 10, &mut Guard::new(&mut sink));
        assert_eq!(sink.work, 1 + 1_311 / WORK_READS);
    }

    #[test]
    fn pred_replay_polls_across_short_rejected_lists_and_activations() {
        use super::super::dl_norm::DlAx;
        use super::super::index::{Axioms, Interner};
        use crate::model::{Class, ObjectProperty};
        use std::cell::Cell;

        struct Refuse<'a>(&'a DlRun, Cell<usize>);
        impl Sink for Refuse<'_> {
            fn me(&mut self, _: Concl) {
                panic!("unexpected conclusion")
            }
            fn send(&mut self, _: Ex, _: Concl) {
                panic!("unexpected message")
            }
            fn dl(&self) -> &DlRun {
                self.0
            }
            fn go_on(&self) -> bool {
                self.1.set(self.1.get() + 1);
                false
            }
        }
        let mut it = Interner::new();
        let a = it.class(&Class::new("urn:A"));
        let b = it.class(&Class::new("urn:B"));
        let r = it.object_role(&ObjectProperty::new("urn:r"));
        let f = it.node(Node::Exist(r, b));
        let mut ax = Axioms::default();
        ax.subs.push((a, f));
        ax.dl = Some(Box::new(DlAx {
            counting: true,
            ..DlAx::default()
        }));
        let ix = Index::build(&ax, &mut it, None, &|| false).unwrap();
        // Eager runs bypass virtual universals, which have their own work polls.
        let run = DlRun::new(true, Default::default());
        assert!(dix(&ix).counting);
        let mut st = State::default();
        let x = ds(&mut st);
        x.insert_edge(f, b);
        x.sent.insert((b, a));
        // No body matches the new F(f, A) premise. Counting runs do not
        // perform the non-counting work check at the start of each list.
        let ids = (0..16)
            .map(|_| {
                run.table
                    .push(Clause::new(vec![Lit::x(b)], vec![Lit::y(a)]))
            })
            .collect();
        x.pred_in.insert(b, ids);
        let l = Lit::f(f, a);
        let clause = Clause::new(vec![], vec![l]);
        for expected in [0, 1] {
            let mut out = Refuse(&run, Cell::new(0));
            process(&ix, TOP, &mut st, 0, &clause, &[l], &mut out);
            assert_eq!(out.1.get(), expected);
            assert_eq!(st.interrupted, expected == 1);
            assert_eq!(dl(&st).unwrap().store.interrupted, expected == 1);
        }
    }

    #[test]
    fn pred_replay_charges_candidates_before_examining_their_roles() {
        let mut st = State::default();
        ds(&mut st).pred_in.insert(7, (0..11).collect());
        let mut out = Charges {
            limit: Some(0),
            ..Default::default()
        };
        assert!(charge_pred_replay(&mut st, 7, &mut out));
        assert_eq!(out.work, 0);
        assert!(!charge_pred_replay(&mut st, 7, &mut out));
        assert_eq!(out.work, 1);
        assert_eq!(dl(&st).unwrap().scan_reads, 6);
    }

    /// Item 1396: in a run that counts, Pred over a successor whose restrictions the
    /// context does not hold charges the scan, checks the run's bounds before it scans, and
    /// a refusal interrupts the context without a conclusion. Without the check the scan
    /// passed over every candidate and the bound never saw it.
    #[test]
    fn pred_in_a_counting_run_checks_its_bounds_after_charging_a_scan() {
        use super::super::dl_norm::DlAx;
        use super::super::index::{Axioms, Interner};
        use crate::model::Class;
        use std::cell::Cell;

        struct Refuse<'a> {
            run: &'a DlRun,
            work: usize,
            refusals: Cell<usize>,
            out: usize,
        }
        impl Sink for Refuse<'_> {
            fn send(&mut self, _: Ex, _: Concl) {
                self.out += 1;
            }
            fn me(&mut self, _: Concl) {
                self.out += 1;
            }
            fn dl(&self) -> &DlRun {
                self.run
            }
            fn worked(&mut self, n: usize) {
                self.work += n;
            }
            // the bound refuses once any work is charged
            fn go_on(&self) -> bool {
                let go = self.work == 0;
                if !go {
                    self.refusals.set(self.refusals.get() + 1);
                }
                go
            }
        }

        let mut it = Interner::new();
        let a = it.class(&Class::new("http://ex.org/A"));
        let b = it.class(&Class::new("http://ex.org/B"));
        let mut ax = Axioms::default();
        ax.subs.push((a, b));
        ax.dl = Some(Box::new(DlAx {
            counting: true,
            order: true,
            ..DlAx::default()
        }));
        let mut ix = Index::build(&ax, &mut it, None, &|| false).unwrap();
        {
            let dx = ix.dl.as_deref_mut().unwrap();
            assert!(dx.counting);
            assert!(dx.root.is_none());
            // 64 restrictions reach B, none of which the context holds
            dx.by_succ.insert(b, (10_000..10_064).collect());
        }
        let run = DlRun::new(false, Default::default());
        let cid = run.table.push(Clause::new(Vec::new(), vec![Lit::y(b)]));
        for counting in [true, false] {
            ix.dl.as_deref_mut().unwrap().counting = counting;
            let mut st = State {
                init: true,
                ..State::default()
            };
            ds(&mut st);
            let mut out = Refuse {
                run: &run,
                work: 0,
                refusals: Cell::new(0),
                out: 0,
            };
            assert!(pred_c(&ix, a, &mut st, b, cid, &mut out));
            assert_eq!(out.out, 0, "no conclusion, counting {counting}");
            assert!(dl(&st).unwrap().store.clauses.is_empty());
            if counting {
                assert_eq!(out.work, 64 / WORK_READS, "the scan is charged");
                assert!(out.refusals.get() >= 1, "the bound is checked");
                assert!(st.interrupted, "the refusal interrupts the context");
                assert!(dl(&st).unwrap().store.interrupted);
            } else {
                // a run that does not count reads the same entries uncharged
                assert_eq!(out.work, 0);
                assert!(!st.interrupted);
            }
        }
    }

    /// Item 1396, round 1 of review: a deadline that passes after the check that follows
    /// the charge still stops Pred's scan through `pred_c`, whether the candidates are all
    /// filtered out, all held by the context, or explicit edges. Each matching candidate
    /// finds no partner and returns at once, so before the fix only the filtered entries
    /// polled and the other two scans ran to the end.
    #[test]
    fn pred_c_stops_its_scan_when_the_deadline_passes_during_it() {
        use super::super::dl_norm::DlAx;
        use super::super::index::{Axioms, Interner};
        use crate::model::Class;
        use std::cell::Cell;

        // the deadline passes after the first check
        struct Deadline<'a> {
            run: &'a DlRun,
            checks: Cell<usize>,
            out: usize,
        }
        impl Sink for Deadline<'_> {
            fn send(&mut self, _: Ex, _: Concl) {
                self.out += 1;
            }
            fn me(&mut self, _: Concl) {
                self.out += 1;
            }
            fn dl(&self) -> &DlRun {
                self.run
            }
            fn worked(&mut self, _: usize) {}
            fn go_on(&self) -> bool {
                self.checks.set(self.checks.get() + 1);
                self.checks.get() <= 1
            }
        }

        let mut it = Interner::new();
        let a = it.class(&Class::new("http://ex.org/A"));
        let b = it.class(&Class::new("http://ex.org/B"));
        let mut ax = Axioms::default();
        ax.subs.push((a, b));
        ax.dl = Some(Box::new(DlAx {
            counting: true,
            order: true,
            ..DlAx::default()
        }));
        let mut ix = Index::build(&ax, &mut it, None, &|| false).unwrap();
        let n = 4 * PRODUCT_POLL;
        let cands: Vec<Ex> = (10_000..10_000 + n as Ex).collect();
        let run = DlRun::new(false, Default::default());
        // A(x) → B(y): Pred needs a premise with F(f, A), which no candidate has
        let cid = run
            .table
            .push(Clause::new(vec![Lit::x(a)], vec![Lit::y(b)]));
        for case in ["filtered", "held", "explicit"] {
            {
                let dx = ix.dl.as_deref_mut().unwrap();
                assert!(dx.counting && dx.root.is_none());
                if case == "explicit" {
                    dx.by_succ.remove(&b);
                } else {
                    dx.by_succ.insert(b, cands.clone());
                }
            }
            let mut st = State {
                init: true,
                ..State::default()
            };
            let x = ds(&mut st);
            if case == "explicit" {
                for &e in &cands {
                    x.insert_edge(e, b);
                }
            }
            if case == "held" {
                for &e in &cands {
                    st.subs.insert(e);
                }
            }
            let mut out = Deadline {
                run: &run,
                checks: Cell::new(0),
                out: 0,
            };
            assert!(pred_c(&ix, a, &mut st, b, cid, &mut out), "{case}");
            assert_eq!(out.out, 0, "no conclusion, {case}");
            assert!(
                out.checks.get() >= 2,
                "the scan checks the deadline, {case}"
            );
            assert!(
                st.interrupted,
                "the deadline interrupts the context, {case}"
            );
            assert!(dl(&st).unwrap().store.interrupted, "{case}");
        }
    }

    /// Item 1396: the scan checks the bounds after every `every` candidate entries it
    /// reads, matching or not, and a refusal stops it.
    #[test]
    fn a_polled_scan_ticks_over_filtered_candidates_and_stops_on_refusal() {
        let mut dx = DlIx::default();
        dx.by_succ.insert(10, (1..=10).collect());
        let mut st = State::default();
        // the context holds 5 and 10, so the scan passes over the eight others
        st.subs.insert(5);
        st.subs.insert(10);
        ds(&mut st);
        let mut ticks = 0;
        let mut seen = Vec::new();
        assert!(for_each_reaching_polled(&dx, &st, 10, 3, |e| {
            match e {
                None => ticks += 1,
                Some(e) => seen.push(e),
            }
            true
        }));
        assert_eq!(seen, vec![5, 10]);
        assert_eq!(ticks, 10 / 3, "one tick for every three candidates read");
        // the candidates that match tick as well: with all ten held, three ticks
        let mut all = State::default();
        for e in 1..=10 {
            all.subs.insert(e);
        }
        let x = ds(&mut all);
        // and so do explicit edges, read once each where they meet a held candidate
        x.insert_edge(10, 10);
        x.insert_edge(11, 10);
        let (mut ticks, mut seen) = (0, 0);
        assert!(for_each_reaching_polled(&dx, &all, 10, 3, |e| {
            match e {
                None => ticks += 1,
                Some(_) => seen += 1,
            }
            true
        }));
        assert_eq!((seen, ticks), (11, 12 / 3));
        // a hypothetical successor ticks over its explicit edges
        dx.of_hyp.insert(10, 7);
        let mut ticks = 0;
        assert!(for_each_reaching_polled(&dx, &all, 10, 1, |e| {
            ticks += usize::from(e.is_none());
            true
        }));
        assert_eq!(ticks, 2);
        dx.of_hyp.remove(&10);
        // a refusal at the first tick stops the scan before the first match
        let mut seen = Vec::new();
        assert!(!for_each_reaching_polled(&dx, &st, 10, 3, |e| match e {
            None => false,
            Some(e) => {
                seen.push(e);
                true
            }
        }));
        assert!(seen.is_empty());
        // without a period the scan never ticks, as `for_each_reaching`
        let mut ticks = 0;
        assert!(for_each_reaching_polled(&dx, &st, 10, usize::MAX, |e| {
            ticks += usize::from(e.is_none());
            true
        }));
        assert_eq!(ticks, 0);
    }

    /// Item 1396, round 2 of review: an entry that both streams hold counts as two reads
    /// one at a time, so the scan checks its bounds after exactly every `every` reads and
    /// does not carry the count one past a period.
    #[test]
    fn a_polled_scan_checks_exactly_every_period_across_a_duplicate() {
        let mut dx = DlIx::default();
        dx.by_succ.insert(30, (1..=20).collect());
        let mut st = State::default();
        for e in 1..=20 {
            st.subs.insert(e);
        }
        // the tenth read is the first half of the duplicate 10
        ds(&mut st).insert_edge(10, 30);
        let (mut seen, mut polls) = (0usize, Vec::new());
        assert!(for_each_reaching_polled(&dx, &st, 30, 10, |e| {
            match e {
                None => polls.push(seen),
                Some(_) => seen += 1,
            }
            true
        }));
        // 21 reads of 20 entries, with checks after reads 10 and 20, which follow the
        // entries 10 and 19
        assert_eq!(seen, 20);
        assert_eq!(polls, vec![10, 19]);
    }

    #[test]
    fn for_each_reaching_merges_sorted_unique_and_handles_early_stop() {
        let mut dx = DlIx::default();
        // `by_succ[10]` is strictly ascending as built by `DlIx::build`.
        dx.by_succ.insert(10, vec![2, 5, 8, 12, 15]);
        // Hypothetical successor `20` should ignore `by_succ`.
        dx.of_hyp.insert(20, 7);
        dx.by_succ.insert(20, vec![1, 3]);

        let mut st = State::default();
        // Active unit edges: 2, 8, 15 (5 and 12 are absent from `subs`).
        st.subs.insert(2);
        st.subs.insert(8);
        st.subs.insert(15);
        // Insert explicit edges out of order across multiple targets, including an overlap (8).
        let x = ds(&mut st);
        x.insert_edge(99, 30);
        x.insert_edge(14, 10);
        x.insert_edge(8, 10);
        x.insert_edge(4, 10);
        x.insert_edge(7, 20);
        x.insert_edge(1, 5);
        x.insert_edge(14, 10); // duplicate must be ignored

        let mut visited = Vec::new();
        let completed = for_each_reaching(&dx, &st, 10, |e| {
            visited.push(e);
            true
        });
        assert!(completed);
        assert_eq!(visited, vec![2, 4, 8, 14, 15]);

        // Early stop after second element.
        visited.clear();
        let completed = for_each_reaching(&dx, &st, 10, |e| {
            visited.push(e);
            visited.len() < 2
        });
        assert!(!completed);
        assert_eq!(visited, vec![2, 4]);

        // Hypothetical successor visits only explicit edges to `20`, ignoring `by_succ[20]`.
        visited.clear();
        let completed = for_each_reaching(&dx, &st, 20, |e| {
            visited.push(e);
            true
        });
        assert!(completed);
        assert_eq!(visited, vec![7]);

        // Target with no explicit edges and matching units still returns units cleanly.
        dx.by_succ.insert(40, vec![2, 15]);
        visited.clear();
        assert!(for_each_reaching(&dx, &st, 40, |e| {
            visited.push(e);
            true
        }));
        assert_eq!(visited, vec![2, 15]);
    }

    #[test]
    fn blocked_clause_carries_remainder_and_polls_go_on_on_actual_saturation_sink() {
        use super::super::dl_norm::DlAx;
        use super::super::index::{Axioms, Interner};
        use super::super::saturate::{Bounds, Contexts, Ctx, Stop, saturate_counted};
        use crate::model::Class;
        use std::sync::OnceLock;
        use std::sync::atomic::{AtomicUsize, Ordering};

        let mut it = Interner::new();
        let p = it.class(&Class::new("http://ex.org/P"));
        let q = it.class(&Class::new("http://ex.org/Q"));
        let r = it.class(&Class::new("http://ex.org/R"));
        let w2 = it.class(&Class::new("http://ex.org/W2"));
        let g1 = it.class(&Class::new("http://ex.org/G1"));
        let g2 = it.class(&Class::new("http://ex.org/G2"));
        assert!(g2 > q && g2 > g1, "G2 must be maximal in P -> Q v G2");

        let mut dl = DlAx {
            counting: true,
            order: true,
            ..DlAx::default()
        };
        dl.least.push((g1, None));
        dl.least.push((g2, Some(w2)));
        dl.blockers.insert(g2, vec![g1]);

        let mut ax = Axioms::default();
        ax.subs.push((g2, w2));
        ax.dl = Some(Box::new(dl));
        let ix = Index::build(&ax, &mut it, None, &|| false).unwrap();
        let dx = dix(&ix);

        // 1. Remainder carry across consecutive small calls + go_on() poll with stopped() == false.
        {
            let mut st = State::default();
            let x = ds(&mut st);
            x.store.add(Clause::new(
                vec![Lit::x(p)],
                vec![Lit::x(q), Lit::x(r), Lit::x(g1)],
            ));
            x.store.clauses.last_mut().unwrap().set_dead_for_test(true);
            let c = Clause::new(vec![Lit::x(p)], vec![Lit::x(q), Lit::x(g2)]);
            let mut sink = Charges {
                limit: Some(0),
                ..Charges::default()
            };
            // First call: 1 unit + 1 body + (1 body + 2 head + 1 blocker + 1 probe + 1 entry) = 8 < 16.
            {
                let mut guard = Guard::new(&mut sink);
                assert_eq!(
                    blocked_clause(dx, &mut st, &c, g2, w2, &mut guard),
                    BlockerScan::Clear
                );
            }
            assert_eq!(sink.work, 0);
            assert_eq!(super::dl(&st).unwrap().scan_reads, 8);
            // Second call: 8 + 8 = 16 -> charges 1 work unit, polls go_on() which sees 1 > 0 -> Aborted
            // even though Charges::stopped() stays false.
            {
                let mut guard = Guard::new(&mut sink);
                assert!(!guard.stopped());
                assert_eq!(
                    blocked_clause(dx, &mut st, &c, g2, w2, &mut guard),
                    BlockerScan::Aborted
                );
            }
            assert_eq!(sink.work, 1);
            assert_eq!(super::dl(&st).unwrap().scan_reads, 0);
        }

        // Helper building a pre-populated single-context saturation with 4,000 dead G1 clauses
        // and one live queued `P -> Q v G2` clause, then running `saturate_counted` (actual `Out`).
        let run_real_sink = |steps: bool,
                             work_limit: Option<usize>,
                             cancel_after_polls: Option<usize>| {
            let ctx: Contexts = (0..it.nodes.len()).map(|_| OnceLock::new()).collect();
            let c0 = Box::new(Ctx::default());
            {
                let mut st = c0.st.lock();
                st.init = true;
                st.subs.insert(p);
                let x = ds(&mut st);
                for _ in 0..4_000 {
                    // Add directly via dead-marked distinct-body clauses so every entry sits in by_lit[G1].
                    let cl = Clause::new(vec![Lit::x(p)], vec![Lit::x(q), Lit::x(r), Lit::x(g1)]);
                    let id = x.store.clauses.len() as u32;
                    let sig = cl.sig();
                    x.store.add(cl);
                    if let Some(last) = x.store.clauses.last_mut() {
                        last.set_dead_for_test(true);
                    }
                    // Ensure dead clauses keep growing `by_lit[G1]` even if identical.
                    let _ = (id, sig);
                }
                // `Store::add` inserts whenever existing duplicates are dead; confirm 4,000 entries.
                assert!(
                    x.store.clauses.len() >= 4_000,
                    "expected >= 4000 dead clauses in by_lit[G1], got {}",
                    x.store.clauses.len()
                );
                let live = Clause::new(vec![Lit::x(p)], vec![Lit::x(q), Lit::x(g2)]);
                assert!(x.store.add(live).is_some());
            }
            c0.started.store(true, Ordering::Release);
            c0.todo.lock().push(Concl::Sub(p));
            assert!(ctx[p as usize].set(c0).is_ok());

            let dl_run = DlRun::default();
            if let Some(lim) = work_limit {
                dl_run.set_work_limit(lim);
            }
            let polls = AtomicUsize::new(0);
            let cancel_fn = || {
                let n = polls.fetch_add(1, Ordering::Relaxed) + 1;
                cancel_after_polls.is_some_and(|after| n >= after)
            };
            let bounds = Bounds {
                threads: 1,
                deadline: None,
                max_memory: None,
                cancelled: cancel_after_polls.map(|_| &cancel_fn as &(dyn Fn() -> bool + Sync)),
                charge: None,
                base_memory: 0,
                base_queued: 1,
                peak_memory: 0,
                paid_memory: 0,
                dynamic: None,
                dl: Some(&dl_run),
                partial: true,
                steps,
            };
            let (_totals, stop) = saturate_counted(&ix, &ctx, &[], &[p], &[], &bounds);
            let st = ctx[p as usize].get().unwrap().st.lock();
            let x = super::dl(&st).unwrap();
            let interrupted = x.store.interrupted;
            let emitted_w2 = x
                .store
                .live_clauses()
                .any(|s| s.c.head().contains(&Lit::x(w2)));
            (stop, dl_run.work(), interrupted, emitted_w2)
        };

        // 2a. Non-stepped cancellation stops the blocker scan promptly via Out::go_on().
        let (stop, work, interrupted, emitted_w2) = run_real_sink(false, None, Some(2));
        assert_eq!(stop, Some(Stop::Cancelled));
        assert!(
            work < 50,
            "cancellation should abort long scan early, work={work}"
        );
        assert!(interrupted, "aborted scan must mark store interrupted");
        assert!(!emitted_w2, "aborted scan must not emit witness W2");

        // 2b. Non-stepped work limit stops the blocker scan promptly via Out::go_on().
        let (stop, work, interrupted, emitted_w2) = run_real_sink(false, Some(4), None);
        assert!(matches!(stop, Some(Stop::Work { .. })), "got {stop:?}");
        assert!(
            work <= 10,
            "work limit 4 should abort scan promptly, work={work}"
        );
        assert!(interrupted, "aborted scan must mark store interrupted");
        assert!(!emitted_w2, "aborted scan must not emit witness W2");

        // 2c. Stepped work limit stops via Out::go_on()'s local `dl().past(self.work)` before
        //     a global stop is published and propagates BlockerScan::Aborted to process().
        let (stop, work, interrupted, emitted_w2) = run_real_sink(true, Some(4), None);
        assert!(matches!(stop, Some(Stop::Work { .. })), "got {stop:?}");
        assert!(
            work <= 10,
            "stepped work limit 4 should abort scan promptly, work={work}"
        );
        assert!(
            interrupted,
            "stepped aborted scan must mark store interrupted"
        );
        assert!(!emitted_w2, "stepped aborted scan must not emit witness W2");
    }

    #[test]
    fn dlix_carried_propagates_unqualified_and_qualified_inverses_for_lazy_only() {
        use super::super::dl_norm::{Allowed, normalize};
        use super::super::index::{Axioms, Interner, RoleName};
        use crate::model::{
            AxiomKind, Class, ClassExpression, ObjectProperty, ObjectPropertyExpression,
            SubObjectPropertyExpression,
        };

        let cl = |s: &str| ClassExpression::Class(Class::new(format!("http://ex.org/{s}")));
        let op = |s: &str| {
            ObjectPropertyExpression::Property(ObjectProperty::new(format!("http://ex.org/{s}")))
        };
        let inv_op = |s: &str| {
            ObjectPropertyExpression::InverseOf(ObjectProperty::new(format!("http://ex.org/{s}")))
        };
        let axs = [
            AxiomKind::SubObjectPropertyOf(
                SubObjectPropertyExpression::Expression(op("p")),
                inv_op("r"),
            ),
            AxiomKind::SubObjectPropertyOf(
                SubObjectPropertyExpression::Expression(op("p")),
                op("s"),
            ),
            AxiomKind::SubClassOf(
                cl("Root"),
                ClassExpression::ObjectSomeValuesFrom(op("r"), Box::new(cl("Mid"))),
            ),
            AxiomKind::SubClassOf(
                cl("Mid"),
                ClassExpression::ObjectSomeValuesFrom(op("p"), Box::new(cl("Extra"))),
            ),
            AxiomKind::SubClassOf(cl("Mid"), cl("Guard")),
            // Lazy-only cardinality counting r⁻ (which has carried inverse r):
            AxiomKind::SubClassOf(
                ClassExpression::ObjectIntersectionOf(
                    [
                        cl("Guard"),
                        ClassExpression::ObjectMinCardinality(2, inv_op("r"), None),
                    ]
                    .into_iter()
                    .collect(),
                ),
                ClassExpression::Class(Class::nothing()),
            ),
            // Qualified lazy cardinality over s.QualB so s_QualB is registered in dx.quals:
            AxiomKind::SubClassOf(
                ClassExpression::ObjectIntersectionOf(
                    [
                        cl("Guard"),
                        ClassExpression::ObjectMinCardinality(
                            2,
                            op("s"),
                            Some(Box::new(cl("QualB"))),
                        ),
                    ]
                    .into_iter()
                    .collect(),
                ),
                cl("Out"),
            ),
            // Trigger Tier D without any positive ObjectMaxCardinality:
            AxiomKind::SubClassOf(
                cl("U0"),
                ClassExpression::ObjectUnionOf([cl("U1"), cl("U2")].into_iter().collect()),
            ),
        ];
        let refs: Vec<&AxiomKind> = axs.iter().collect();
        let mut it = Interner::new();
        let mut ax = Axioms::default();
        let allowed = Allowed {
            counting: true,
            rooted: false,
            order: true,
            ..Allowed::default()
        };
        let (taken, dl) = normalize(&refs, &mut it, &mut ax, None, &|| false, allowed)
            .unwrap()
            .unwrap();
        assert!(taken.iter().all(|&t| t), "all axioms should be taken");
        assert!(
            dl.atmost.is_empty(),
            "fixture must have no positive at-most"
        );
        assert!(
            !dl.lazy.is_empty(),
            "fixture must have guarded lazy clauses"
        );
        ax.dl = Some(Box::new(dl));
        let ix = Index::build(&ax, &mut it, None, &|| false).unwrap();
        let dx = dix(&ix);
        assert!(dx.atmosts.is_empty());
        assert!(!dx.lazy.is_empty());

        let s_role = it.role(RoleName::Object(ObjectProperty::new("http://ex.org/s")));
        let s_inv = it.role(RoleName::Inverse(ObjectProperty::new("http://ex.org/s")));
        let qual_b = it.class(&Class::new("http://ex.org/QualB"));
        let q_idx = dx
            .quals
            .iter()
            .position(|&(r, b)| r == s_role && b == qual_b)
            .expect("qualified role s_QualB must be registered");
        let q_inv = dx.base + 2 * (q_idx as Role) + 1;

        assert!(
            dx.carries(s_inv),
            "lazy-only predecessor merge must carry unqualified inverse s⁻"
        );
        assert!(
            dx.carries(q_inv),
            "lazy-only predecessor merge must carry qualified inverse (s_QualB)⁻"
        );
    }

    #[test]
    fn tested_class_ignores_eager_conjunction_cores_without_neg_bits() {
        // Test contexts carry the tested class alongside one or more denied (`NEG`) classes.
        assert_eq!(tested_class(&[5, 9 | NEG]), Some(5));
        assert_eq!(tested_class(&[5, 7 | NEG, 9 | NEG]), Some(5));
        // Eager conjunction contexts carry only positive expressions (no `NEG` bit) and
        // must never be misidentified as a test of their first member.
        assert_eq!(tested_class(&[2, 5]), None);
        assert_eq!(tested_class(&[2, 5, 8]), None);
        assert_eq!(tested_class(&[]), None);
        assert_eq!(tested_class(&[9 | NEG]), None);
    }

    #[test]
    fn core_changed_checks_positive_and_denied_members() {
        let mut changed = vec![false; 12];
        assert!(!core_changed(&[2, 5], &changed));
        assert!(!core_changed(&[5, 9 | NEG], &changed));

        // Marking a denied class in a test core invalidates the test context.
        changed[9] = true;
        assert!(core_changed(&[5, 9 | NEG], &changed));
        assert!(!core_changed(&[2, 5], &changed));

        // Marking a positive member in an eager conjunction core invalidates it.
        changed[9] = false;
        changed[5] = true;
        assert!(core_changed(&[2, 5], &changed));
        assert!(core_changed(&[5, 9 | NEG], &changed));

        // Any expression outside `changed` is conservatively treated as changed.
        changed[5] = false;
        assert!(core_changed(&[2, 20], &changed));
        assert!(core_changed(&[2, 20 | NEG], &changed));
    }

    #[test]
    fn names_changed_checks_neg_and_edge_restrictions_only() {
        let mut st = State::default();
        let x = ds(&mut st);
        x.neg.push(4);
        // Edge `(e = 3, v = 100)` targets a dynamic context id `100` past `changed.len()`.
        // `names_changed` must check the restriction `e = 3` and NOT treat target `v = 100`
        // as an out-of-range changed expression.
        x.insert_edge(3, 100);

        let mut changed = vec![false; 10];
        assert!(!x.names_changed(&changed));

        changed[4] = true;
        assert!(x.names_changed(&changed));

        changed[4] = false;
        changed[3] = true;
        assert!(x.names_changed(&changed));

        changed[3] = false;
        assert!(!x.names_changed(&changed));
    }

    #[test]
    fn has_pending_candidate_admits_four_entry_hash_table_layout() {
        use super::super::index::{Axioms, Interner};
        use super::super::saturate::Contexts;
        use std::sync::OnceLock;

        let doc = crate::ofn_read::parse(
            "Prefix(:=<urn:dl-cand4:>)\nOntology(\n\
             Declaration(Class(:Root))\n\
             Declaration(Class(:C0))\n\
             Declaration(Class(:C1))\n\
             Declaration(Class(:C2))\n\
             Declaration(Class(:C3))\n\
             )",
        )
        .unwrap();
        let mut it = Interner::new();
        let mut ax = Axioms::default();
        for a in &doc.axioms {
            super::super::index::normalize(&a.kind, &mut it, &mut ax);
        }
        ax.classes.extend(it.met_classes());
        let ix = Index::build(&ax, &mut it, None, &|| false).unwrap();
        let n = it.len();
        let ctx: Contexts = (0..n).map(|_| OnceLock::new()).collect();
        let mut root = None;
        let mut targets = Vec::new();
        for &c in &ax.classes {
            if let Node::Class(id) = ix.head(c).node {
                let name = it.classes[id as usize].as_str();
                if name == "urn:dl-cand4:Root" {
                    root = Some(c);
                } else {
                    targets.push(c);
                }
            }
        }
        let x = root.unwrap();
        targets.sort_unstable();
        targets.dedup();
        assert_eq!(targets.len(), 4);

        let entry = ctx[x as usize].get_or_init(Box::default);
        {
            let mut st = entry.st.lock();
            let d = ds(&mut st);
            for &a in &targets {
                d.store.add(Clause::new(Vec::new(), vec![Lit::x(a)]));
            }
        }

        let tested: FxHashSet<(Ex, Ex)> = targets.iter().map(|&a| (x, a)).collect();
        let cs_bytes = 4 * std::mem::size_of::<((u8, Ex), &Clause)>();
        let max_bytes = std::mem::size_of::<Lit>();
        let expected_model =
            super::super::dl_clause::checked_hash_table_bytes(4, std::mem::size_of::<Ex>())
                .unwrap();
        let expected_scratch = cs_bytes + max_bytes + expected_model;

        #[cfg(any(
            target_feature = "sse2",
            target_arch = "x86_64",
            target_arch = "aarch64"
        ))]
        assert_eq!(expected_model, 56);

        let mut seen = Vec::new();
        let pending = has_pending_candidate(&ix, &ctx, x, &tested, &mut |bytes| {
            seen.push(bytes);
            true
        });
        assert!(!pending, "all four targets are already in tested");
        assert_eq!(seen, vec![expected_scratch]);

        // A budget strictly below the 8-bucket layout (e.g. between the old 36 B
        // underestimate and the true 56 B layout) must refuse and conservatively report
        // a pending candidate without allocating `model`.
        let old_underestimate = cs_bytes + max_bytes + 4 * (std::mem::size_of::<Ex>() + 1) + 16;
        assert!(old_underestimate < expected_scratch);
        let refused =
            has_pending_candidate(&ix, &ctx, x, &tested, &mut |bytes| bytes < expected_scratch);
        assert!(refused, "budget below 8-bucket layout must refuse");
    }

    #[test]
    fn covering_disjoint_elides_self_and_partner_subsumed_disj_conclusions() {
        // Under rooted Condition C2, named classes over x are pairwise incomparable, so a
        // covering union of pairwise disjoint classes makes every class in the union maximal
        // simultaneously. Fix 1 elides self- and partner-subsumed Disj/Conj resolutions while
        // preserving exact subsumption and unsatisfiability results.
        let doc = crate::ofn_read::parse(
            "Prefix(:=<http://ex.org/>) Ontology(
                SubClassOf(:U ObjectUnionOf(:A :B :C :D :E :F :G :H))
                DisjointClasses(:A :B :C :D :E :F :G :H)
                SubClassOf(:Sub :U)
                SubClassOf(:Sub ObjectComplementOf(:A))
                SubClassOf(:Sub ObjectComplementOf(:B))
                SubClassOf(:Sub ObjectComplementOf(:C))
                SubClassOf(:Sub ObjectComplementOf(:D))
                SubClassOf(:Sub ObjectComplementOf(:E))
                SubClassOf(:Sub ObjectComplementOf(:F))
                SubClassOf(:Sub ObjectComplementOf(:G))
                SubClassOf(:Bad :Sub)
                SubClassOf(:Bad :A)
                ClassAssertion(:U :u)
            )",
        )
        .unwrap();
        let limits = super::super::Limits {
            threads: 1,
            rooted: true,
            rooted_decline: false,
            dl_attempt_work: Some(4_096),
            ..super::super::Limits::default()
        };
        let mut k = super::super::Classifier::of(&doc.axioms);
        let res = k.classify(&limits).unwrap();
        assert!(
            res.complete,
            "covering-disjoint rooted run should finish well under bound"
        );
        assert_eq!(k.excluded().len(), 0);
        let c = |n: &str| crate::model::Class::new(format!("http://ex.org/{n}"));
        assert!(res.taxonomy.is_subclass(&c("Sub"), &c("H")));
        assert!(!res.taxonomy.is_subclass(&c("Sub"), &c("G")));
        assert!(res.taxonomy.is_unsatisfiable(&c("Bad")));
        assert!(
            res.stats.dl_work < 1_024,
            "expected low rooted work without self-resolution blowup, got {}",
            res.stats.dl_work
        );
    }

    #[test]
    fn premise_stable_and_head_x_guards_respect_subs_neg_order_and_counting() {
        use super::super::dl_norm::{Allowed, normalize};
        use super::super::index::{Axioms, Interner};
        use crate::model::Class;

        let doc = crate::ofn_read::parse(
            "Prefix(:=<http://ex.org/>) Ontology(
                DisjointClasses(:A :B)
                SubClassOf(:C ObjectUnionOf(:A :B))
                SubClassOf(:C ObjectSomeValuesFrom(:r :A))
                SubClassOf(:C ObjectSomeValuesFrom(:r :B))
            )",
        )
        .unwrap();
        let mut it = Interner::new();
        let mut ax = Axioms::default();
        let kinds: Vec<_> = doc.axioms.iter().map(|a| &a.kind).collect();
        for kind in &kinds {
            super::super::index::normalize(kind, &mut it, &mut ax);
        }
        let (_, mut dl_ax) = normalize(
            &kinds,
            &mut it,
            &mut ax,
            None,
            &|| false,
            Allowed::default(),
        )
        .unwrap()
        .unwrap();
        let [a, b, c] = ["A", "B", "C"].map(|n| {
            it.class_ex(&Class::new(format!("http://ex.org/{n}")))
                .unwrap()
        });
        let r = it
            .object_role_id(&crate::model::ObjectProperty::new("http://ex.org/r"))
            .unwrap();
        let fa = it.get(&Node::Exist(r, a)).unwrap();
        let fb = it.get(&Node::Exist(r, b)).unwrap();

        dl_ax.order = true;
        dl_ax.counting = true;
        ax.dl = Some(Box::new(dl_ax));
        let ix = Index::build(&ax, &mut it, None, &|| false).unwrap();
        let dx = dix(&ix);

        let mut st = State::default();
        assert!(head_x_kept(&ix, dx, &st, a));
        assert!(!head_x_kept(&ix, dx, &st, BOTTOM));
        assert!(!head_x_holds(&st, a));
        assert!(head_x_holds(&st, TOP));

        // A unit in `st.subs` makes `head_x_holds` true and makes any clause with that atom
        // in its body unstable (since `derive` strips `st.subs` atoms from the body).
        st.subs.insert(c);
        assert!(head_x_holds(&st, c));
        assert!(!premise_stable(&ix, dx, &st, &[Lit::x(c)], &[Lit::x(a)]));
        assert!(premise_stable(&ix, dx, &st, &[Lit::x(b)], &[Lit::x(a)]));

        // A test-context denial (`x.neg`) strips `a` before `holds` or tautology checks.
        ds(&mut st).neg.push(a);
        ds(&mut st).neg.sort_unstable();
        st.subs.insert(a);
        assert!(!head_x_kept(&ix, dx, &st, a));
        assert!(!head_x_holds(&st, a));
        assert!(!premise_stable(&ix, dx, &st, &[], &[Lit::x(a)]));
        ds(&mut st).neg.clear();
        st.subs = Default::default();
        st.subs.insert(c);

        // With `dx.order`, a unit in `st.disj` strips disjoint `X` literals from the head.
        let set = ix.disjoint_of(ix.head(a))[0];
        st.disj.insert(set, b);
        assert!(!head_x_kept(&ix, dx, &st, a));
        assert!(!premise_stable(&ix, dx, &st, &[], &[Lit::x(a)]));
        st.disj.clear();
        assert!(head_x_kept(&ix, dx, &st, a));

        // With `dx.counting`, an `EQ` or `NE` literal in the head can be simplified by `derive`.
        let Made::Lit(eq) = Lit::eq(Term::Fun(fa), Term::Fun(fb)) else {
            unreachable!()
        };
        let Made::Lit(ne) = Lit::ne(Term::Fun(fa), Term::Fun(fb)) else {
            unreachable!()
        };
        assert!(!premise_stable(&ix, dx, &st, &[], &[Lit::x(a), eq]));
        assert!(!premise_stable(&ix, dx, &st, &[], &[Lit::x(a), ne]));
    }

    #[test]
    fn pred_elides_body_head_tautologies_but_keeps_test_denials_and_real_partners() {
        use super::super::dl_norm::{Allowed, normalize};
        use super::super::index::{Axioms, Interner};
        use crate::model::{Class, ObjectProperty};

        let doc = crate::ofn_read::parse(
            "Prefix(:=<http://ex.org/>) Ontology(
                SubClassOf(:A ObjectUnionOf(:B :C))
                SubClassOf(:A ObjectSomeValuesFrom(:r :B))
            )",
        )
        .unwrap();
        let mut it = Interner::new();
        let mut ax = Axioms::default();
        let kinds: Vec<_> = doc.axioms.iter().map(|a| &a.kind).collect();
        for kind in &kinds {
            super::super::index::normalize(kind, &mut it, &mut ax);
        }
        let (_, mut dl_ax) = normalize(
            &kinds,
            &mut it,
            &mut ax,
            None,
            &|| false,
            Allowed::default(),
        )
        .unwrap()
        .unwrap();
        let [a, b, c] = ["A", "B", "C"].map(|n| {
            it.class_ex(&Class::new(format!("http://ex.org/{n}")))
                .unwrap()
        });
        let r = it
            .object_role_id(&ObjectProperty::new("http://ex.org/r"))
            .unwrap();
        let f = it.get(&Node::Exist(r, b)).unwrap();
        dl_ax.root = Some(it.fresh_class());
        ax.dl = Some(Box::new(dl_ax));
        let ix = Index::build(&ax, &mut it, None, &|| false).unwrap();

        let run = DlRun::new(false, Default::default());
        // Successor clause `[B(x)] -> [A(y)]`: lifts to `[...] -> [A(x)]` via `F(f, B)`.
        let cid = run
            .table
            .push(Clause::new(vec![Lit::x(b)], vec![Lit::y(a)]));

        let mut st = State::default();
        // Store only a tautological partner `[A(x)] -> [B(f(x))]`.
        let store = &mut ds(&mut st).store;
        assert!(
            store
                .add(Clause::new(vec![Lit::x(a)], vec![Lit::f(f, b)]))
                .is_some()
        );
        let mut max = Vec::new();
        while store.next(&ix, None, &mut max).is_some() {}

        struct RunSink<'a>(&'a DlRun);
        impl Sink for RunSink<'_> {
            fn send(&mut self, _: Ex, _: Concl) {}
            fn me(&mut self, _: Concl) {}
            fn dl(&self) -> &DlRun {
                self.0
            }
        }

        // 1. With only `[A(x)] -> [B(f(x))]`, Pred elides the `[A(x)] -> [A(x)]` tautology.
        {
            let mut out = RunSink(&run);
            let mut guard = Guard::new(&mut out);
            let mut found = Found::default();
            assert!(pred(&ix, &st, f, cid, None, &mut found, &mut guard));
            assert!(found.prods.is_empty());
            assert!(found.one.is_empty());
        }

        // 2. When `A` is denied in a test context (`x.neg`), `[A(x)] -> [A(x)]` simplifies to
        // `[A(x)] -> []`, so Pred MUST NOT elide it.
        ds(&mut st).neg.push(a);
        {
            let mut out = RunSink(&run);
            let mut guard = Guard::new(&mut out);
            let mut found = Found::default();
            assert!(pred(&ix, &st, f, cid, None, &mut found, &mut guard));
            assert_eq!(found.prods.len(), 1);
            assert_eq!(found.prods[0].0[0].len(), 1);
        }
        ds(&mut st).neg.clear();

        // 3. Adding a non-tautological partner `[C(x)] -> [B(f(x))]` yields only that partner.
        let store = &mut ds(&mut st).store;
        assert!(
            store
                .add(Clause::new(vec![Lit::x(c)], vec![Lit::f(f, b)]))
                .is_some()
        );
        while store.next(&ix, None, &mut max).is_some() {}
        {
            let mut out = RunSink(&run);
            let mut guard = Guard::new(&mut out);
            let mut found = Found::default();
            assert!(pred(&ix, &st, f, cid, None, &mut found, &mut guard));
            assert_eq!(found.prods.len(), 1);
            assert_eq!(found.prods[0].0[0], vec![(vec![Lit::x(c)], vec![])]);
        }

        // 4. Once `A` holds as a unit in `st.subs`, Pred skips the entire clause in Pass 0.
        st.subs.insert(a);
        {
            let mut out = RunSink(&run);
            let mut guard = Guard::new(&mut out);
            let mut found = Found::default();
            assert!(pred(&ix, &st, f, cid, None, &mut found, &mut guard));
            assert!(found.prods.is_empty());
        }
    }

    #[test]
    fn process_disj_many_short_posting_lists_polls_and_stops() {
        use super::super::dl_norm::{Allowed, normalize};
        use super::super::index::{Axioms, Interner};
        use crate::model::Class;
        use std::cell::Cell;

        // Short 2-literal current clause (`Aux ∨ D0`, max `D0`) paired against 1,199
        // individually short 2-literal redundant partner clauses (`D0 ∨ Di`, max `Di`),
        // each sitting alone in a length-1 posting list `by_x[Di]` across a 1,200-member
        // disjointness set. Because the current clause has only 2 literals, pre-Disj checks
        // (`premise_stable_metered`) consume only a handful of reads and never trip a poll;
        // polling must therefore fire inside the Disj loop across the many short postings.
        let n = 1200usize;
        let mut src = String::from(
            "Prefix(:=<http://ex.org/>) Ontology(
                SubClassOf(:Trigger ObjectUnionOf(:Aux :D0))
                DisjointClasses(",
        );
        for i in 0..n {
            src.push_str(&format!(" :D{i}"));
        }
        src.push_str(")\n)");
        let doc = crate::ofn_read::parse(&src).unwrap();

        let mut it = Interner::new();
        let mut ax = Axioms::default();
        let kinds: Vec<_> = doc.axioms.iter().map(|a| &a.kind).collect();
        for kind in &kinds {
            super::super::index::normalize(kind, &mut it, &mut ax);
        }
        let (_, mut dl_ax) = normalize(
            &kinds,
            &mut it,
            &mut ax,
            None,
            &|| false,
            Allowed::default(),
        )
        .unwrap()
        .unwrap();
        dl_ax.root = Some(it.fresh_class());
        ax.dl = Some(Box::new(dl_ax));
        let ix = Index::build(&ax, &mut it, None, &|| false).unwrap();

        let aux = it.class_ex(&Class::new("http://ex.org/Aux")).unwrap();
        let ds_ex: Vec<Ex> = (0..n)
            .map(|i| {
                it.class_ex(&Class::new(format!("http://ex.org/D{i}")))
                    .unwrap()
            })
            .collect();
        let d0 = ds_ex[0];
        // Ensure ordering `aux < d0 < d1..dn-1` so `Aux ∨ D0` has max `D0` and each `D0 ∨ Di`
        // has max `Di` (each length-1 posting list `by_x[Di]`).
        assert!(aux < d0);
        for &di in &ds_ex[1..] {
            assert!(d0 < di);
        }

        let build_state = || {
            let mut st = State::default();
            let store = &mut ds(&mut st).store;
            let mut max = Vec::new();
            for &di in &ds_ex[1..] {
                assert!(
                    store
                        .add(Clause::new(Vec::new(), vec![Lit::x(d0), Lit::x(di)]))
                        .is_some()
                );
                let _ = store.next(&ix, None, &mut max).unwrap();
                assert_eq!(max, vec![Lit::x(di)]);
            }
            for &di in &ds_ex[1..] {
                assert_eq!(store.by_x.get(&di).map(Vec::len), Some(1));
            }
            let clause = Clause::new(Vec::new(), vec![Lit::x(aux), Lit::x(d0)]);
            assert!(store.add(clause.clone()).is_some());
            let id = store.next(&ix, None, &mut max).unwrap();
            assert_eq!(max, vec![Lit::x(d0)]);
            (st, id, clause, max)
        };

        struct ProbeSink<'a> {
            run: &'a DlRun,
            polls: Cell<usize>,
            stop_at: usize,
            cadence: Cell<usize>,
            emitted: usize,
        }
        impl Sink for ProbeSink<'_> {
            fn send(&mut self, _: Ex, _: Concl) {
                self.emitted += 1;
            }
            fn me(&mut self, _: Concl) {
                self.emitted += 1;
            }
            fn dl(&self) -> &DlRun {
                self.run
            }
            fn go_on(&self) -> bool {
                let p = self.polls.get() + 1;
                self.polls.set(p);
                p < self.stop_at
            }
            fn meter_reads(&self) -> Option<&Cell<usize>> {
                Some(&self.cadence)
            }
        }

        let run = DlRun::new(false, Default::default());
        // 1. Complete run: all 1,199 short redundant partners are elided, and multiple polls
        // fire inside the Disj loop across the 1,199 length-1 posting lists.
        {
            let (mut st, id, clause, max) = build_state();
            let mut out = ProbeSink {
                run: &run,
                polls: Cell::new(0),
                stop_at: usize::MAX,
                cadence: Cell::new(0),
                emitted: 0,
            };
            process(&ix, TOP, &mut st, id, &clause, &max, &mut out);
            assert!(
                !st.interrupted && !dl(&st).is_some_and(|x| x.store.interrupted),
                "expected uninterrupted complete Disj traversal"
            );
            assert_eq!(out.emitted, 0, "all redundant Disj partners must be elided");
            assert!(
                out.polls.get() >= 2,
                "expected >= 2 polls across 1,199 short Disj postings, got {}",
                out.polls.get()
            );
        }

        // 2. Stopping on poll #1 (inside Disj, since pre-Disj reads on the 2-literal clause
        // are << METER_CHECK) halts cleanly and marks the context interrupted.
        {
            let (mut st, id, clause, max) = build_state();
            let mut out = ProbeSink {
                run: &run,
                polls: Cell::new(0),
                stop_at: 1,
                cadence: Cell::new(0),
                emitted: 0,
            };
            process(&ix, TOP, &mut st, id, &clause, &max, &mut out);
            assert_eq!(out.polls.get(), 1);
            assert!(
                st.interrupted || dl(&st).is_some_and(|x| x.store.interrupted),
                "expected stopped sink inside Disj loop to interrupt process"
            );
        }
    }

    #[test]
    fn pred_retained_partner_then_long_rejected_tail_polls_in_replay() {
        use super::super::dl_norm::{Allowed, normalize};
        use super::super::index::{Axioms, Interner};
        use crate::model::{Class, ObjectProperty};
        use std::cell::Cell;

        // One surviving partner followed by 1,200 tautological partners reaches Pred's replay
        // pass (`push_cb`). Allowing Pass 1 to finish and refusing on the next poll must stop
        // cooperatively inside the replay pass and release all reserved bytes.
        let tail = 1200usize;
        let mut src = String::from(
            "Prefix(:=<http://ex.org/>) Ontology(
                SubClassOf(:A ObjectUnionOf(:B :C))
                SubClassOf(:A ObjectSomeValuesFrom(:r :B))\n",
        );
        for i in 0..tail {
            src.push_str(&format!("Declaration(Class(:E{i}))\n"));
        }
        src.push(')');
        let doc = crate::ofn_read::parse(&src).unwrap();

        let mut it = Interner::new();
        let mut ax = Axioms::default();
        let kinds: Vec<_> = doc.axioms.iter().map(|a| &a.kind).collect();
        for kind in &kinds {
            super::super::index::normalize(kind, &mut it, &mut ax);
        }
        let (_, mut dl_ax) = normalize(
            &kinds,
            &mut it,
            &mut ax,
            None,
            &|| false,
            Allowed::default(),
        )
        .unwrap()
        .unwrap();
        let [a, b, c] = ["A", "B", "C"].map(|n| {
            it.class_ex(&Class::new(format!("http://ex.org/{n}")))
                .unwrap()
        });
        let r = it
            .object_role_id(&ObjectProperty::new("http://ex.org/r"))
            .unwrap();
        let f = it.get(&Node::Exist(r, b)).unwrap();
        dl_ax.root = Some(it.fresh_class());
        ax.dl = Some(Box::new(dl_ax));
        let ix = Index::build(&ax, &mut it, None, &|| false).unwrap();

        let run = DlRun::new(false, Default::default());
        let cid = run
            .table
            .push(Clause::new(vec![Lit::x(b)], vec![Lit::y(a)]));

        let mut st = State::default();
        {
            let store = &mut ds(&mut st).store;
            assert!(
                store
                    .add(Clause::new(vec![Lit::x(c)], vec![Lit::f(f, b)]))
                    .is_some()
            );
            for i in 0..tail {
                let ei = it
                    .class_ex(&Class::new(format!("http://ex.org/E{i}")))
                    .unwrap();
                assert!(
                    store
                        .add(Clause::new(vec![Lit::x(a), Lit::x(ei)], vec![Lit::f(f, b)]))
                        .is_some()
                );
            }
            let mut max = Vec::new();
            while store.next(&ix, None, &mut max).is_some() {}
        }

        struct ReplayStopSink<'a> {
            run: &'a DlRun,
            polls: Cell<usize>,
            stop_at: usize,
            cadence: Cell<usize>,
        }
        impl Sink for ReplayStopSink<'_> {
            fn send(&mut self, _: Ex, _: Concl) {}
            fn me(&mut self, _: Concl) {}
            fn dl(&self) -> &DlRun {
                self.run
            }
            fn go_on(&self) -> bool {
                let n = self.polls.get() + 1;
                self.polls.set(n);
                n < self.stop_at
            }
            fn meter_reads(&self) -> Option<&Cell<usize>> {
                Some(&self.cadence)
            }
        }

        // Baseline run (never stops): records total polls across Pass 1 + replay.
        let mut probe = ReplayStopSink {
            run: &run,
            polls: Cell::new(0),
            stop_at: usize::MAX,
            cadence: Cell::new(0),
        };
        {
            let mut guard = Guard::new(&mut probe);
            let mut found = Found::default();
            assert!(pred(&ix, &st, f, cid, None, &mut found, &mut guard));
            assert_eq!(found.prods.len(), 1);
            assert_eq!(found.prods[0].0[0].len(), 1);
        }
        let total_polls = probe.polls.get();

        // Now run with only tautological partners (Pass 1 stops at empty_pos, never enters replay)
        // to know how many polls Pass 1 alone performs.
        let mut st_pass1 = State::default();
        {
            let store = &mut ds(&mut st_pass1).store;
            for i in 0..tail {
                let ei = it
                    .class_ex(&Class::new(format!("http://ex.org/E{i}")))
                    .unwrap();
                assert!(
                    store
                        .add(Clause::new(vec![Lit::x(a), Lit::x(ei)], vec![Lit::f(f, b)]))
                        .is_some()
                );
            }
            let mut max = Vec::new();
            while store.next(&ix, None, &mut max).is_some() {}
        }
        let mut probe_p1 = ReplayStopSink {
            run: &run,
            polls: Cell::new(0),
            stop_at: usize::MAX,
            cadence: Cell::new(0),
        };
        {
            let mut guard = Guard::new(&mut probe_p1);
            let mut found = Found::default();
            assert!(pred(&ix, &st_pass1, f, cid, None, &mut found, &mut guard));
            assert!(found.prods.is_empty());
        }
        let pass1_polls = probe_p1.polls.get();
        assert!(
            total_polls > pass1_polls,
            "expected replay pass to poll beyond Pass 1 (total={total_polls}, pass1={pass1_polls})"
        );

        // Stopping at `pass1_polls + 1` lets Pass 1 finish and stops inside the replay pass.
        let mut stop_replay = ReplayStopSink {
            run: &run,
            polls: Cell::new(0),
            stop_at: pass1_polls + 1,
            cadence: Cell::new(0),
        };
        {
            let mut guard = Guard::new(&mut stop_replay);
            let mut found = Found::default();
            let ok = pred(&ix, &st, f, cid, None, &mut found, &mut guard);
            assert!(!ok, "expected replay pass to stop cooperatively");
            assert!(found.prods.is_empty());
        }
    }

    #[test]
    fn pred_filtered_tail_unrelated_roles_and_dead_postings_polls_in_replay() {
        use super::super::dl_norm::{Allowed, normalize};
        use super::super::index::{Axioms, Interner};
        use crate::model::{Class, ObjectProperty};
        use std::cell::Cell;

        // Exercise raw posting metering before dead/maxima/role filters in all three rooted
        // Pred passes:
        // (1) Counting rooted role need (`for_each_partner_rl`) with 1 matching partner
        //     followed by 1,200 live postings over the same successor with an unrelated role.
        // (2) Successor need at `j = 8` (beyond the 8 cached counts, forcing Pass 2 `count_cb`
        //     recount and Pass 3 `push_cb` fill) with 1 live partner followed by 1,200 dead
        //     postings in `by_succ`.
        let tail = 1200usize;
        let mut src = String::from(
            "Prefix(:=<http://ex.org/>) Ontology(
                SubClassOf(:A ObjectUnionOf(:B0 :C))
                SubClassOf(:A ObjectSomeValuesFrom(:r :B0))
                FunctionalObjectProperty(:r)
                SubClassOf(:C ObjectSomeValuesFrom(:u :B1))
                Declaration(Class(:B1))
                Declaration(Class(:B2))
                Declaration(Class(:B3))
                Declaration(Class(:B4))
                Declaration(Class(:B5))
                Declaration(Class(:B6))
                Declaration(Class(:B7))
                Declaration(Class(:B8))\n",
        );
        for i in 0..tail {
            src.push_str(&format!("Declaration(Class(:E{i}))\n"));
        }
        src.push(')');
        let doc = crate::ofn_read::parse(&src).unwrap();

        let mut it = Interner::new();
        let mut ax = Axioms::default();
        let kinds: Vec<_> = doc.axioms.iter().map(|a| &a.kind).collect();
        for kind in &kinds {
            super::super::index::normalize(kind, &mut it, &mut ax);
        }
        let (_, mut dl_ax) = normalize(
            &kinds,
            &mut it,
            &mut ax,
            None,
            &|| false,
            Allowed {
                counting: true,
                rooted: true,
                ..Allowed::default()
            },
        )
        .unwrap()
        .unwrap();
        let cls = |it: &Interner, name: &str| {
            it.class_ex(&Class::new(format!("http://ex.org/{name}")))
                .unwrap()
        };
        let a = cls(&it, "A");
        let c = cls(&it, "C");
        let bs: Vec<Ex> = (0..9).map(|k| cls(&it, &format!("B{k}"))).collect();
        let es: Vec<Ex> = (0..tail).map(|i| cls(&it, &format!("E{i}"))).collect();
        let r = it
            .object_role_id(&ObjectProperty::new("http://ex.org/r"))
            .unwrap();
        let u = it
            .object_role_id(&ObjectProperty::new("http://ex.org/u"))
            .unwrap();
        let f = it.get(&Node::Exist(r, bs[0])).unwrap();
        dl_ax.root = Some(it.fresh_class());
        ax.dl = Some(Box::new(dl_ax));
        let ix = Index::build(&ax, &mut it, None, &|| false).unwrap();
        assert!(dix(&ix).counting && dix(&ix).root.is_some());

        struct StopAtSink<'a> {
            run: &'a DlRun,
            polls: Cell<usize>,
            stop_at: usize,
            cadence: Cell<usize>,
        }
        impl Sink for StopAtSink<'_> {
            fn send(&mut self, _: Ex, _: Concl) {}
            fn me(&mut self, _: Concl) {}
            fn dl(&self) -> &DlRun {
                self.run
            }
            fn go_on(&self) -> bool {
                let n = self.polls.get() + 1;
                self.polls.set(n);
                n < self.stop_at
            }
            fn meter_reads(&self) -> Option<&Cell<usize>> {
                Some(&self.cadence)
            }
        }

        // Part 1: counting role need with 1 matching role partner + 1,200 unrelated-role postings.
        let run = DlRun::new(false, Default::default());
        let cid_rl = run
            .table
            .push(Clause::new(vec![Lit::ry(r)], vec![Lit::y(a)]));
        let mut st_rl = State::default();
        {
            let store = &mut ds(&mut st_rl).store;
            assert!(
                store
                    .add(Clause::new(vec![Lit::x(c)], vec![Lit::rl(f, r)]))
                    .is_some()
            );
            for &ei in &es {
                assert!(
                    store
                        .add(Clause::new(vec![Lit::x(ei)], vec![Lit::rl(f, u)]))
                        .is_some()
                );
            }
            let mut max = Vec::new();
            while store.next(&ix, None, &mut max).is_some() {}
            assert_eq!(store.by_f.get(&f).map(Vec::len), Some(1 + tail));
        }

        let mut probe_rl = StopAtSink {
            run: &run,
            polls: Cell::new(0),
            stop_at: usize::MAX,
            cadence: Cell::new(0),
        };
        {
            let mut guard = Guard::new(&mut probe_rl);
            let mut found = Found::default();
            assert!(pred(&ix, &st_rl, f, cid_rl, None, &mut found, &mut guard));
            assert_eq!(found.prods.len(), 1);
            assert_eq!(found.prods[0].0.len(), 1);
            assert_eq!(found.prods[0].0[0].len(), 1);
        }
        assert!(
            probe_rl.polls.get() >= 2,
            "expected polls in both Pass 1 and replay over unrelated-role tail, got {}",
            probe_rl.polls.get()
        );
        // Stop on the second poll (inside Pass 3 replay over the unrelated-role tail).
        let mut stop_rl = StopAtSink {
            run: &run,
            polls: Cell::new(0),
            stop_at: 2,
            cadence: Cell::new(0),
        };
        {
            let mut guard = Guard::new(&mut stop_rl);
            let mut found = Found::default();
            let ok = pred(&ix, &st_rl, f, cid_rl, None, &mut found, &mut guard);
            assert!(!ok, "expected unrelated-role tail to stop in replay");
            assert!(found.prods.is_empty());
        }

        // Part 2: 9 successor needs so need `j = 8` is not cached in `counts: [0; 8]`.
        // Need `j = 8` has 1 live partner followed by 1,200 dead postings in `by_succ`.
        let cid_9 = run.table.push(Clause::new(
            bs.iter().map(|&b| Lit::x(b)).collect(),
            vec![Lit::y(a)],
        ));
        let mut st_dead = State::default();
        {
            let store = &mut ds(&mut st_dead).store;
            for &b in &bs {
                assert!(
                    store
                        .add(Clause::new(vec![Lit::x(c)], vec![Lit::f(f, b)]))
                        .is_some()
                );
            }
            let dead_start = store.clauses.len();
            for &ei in &es {
                assert!(
                    store
                        .add(Clause::new(vec![Lit::x(ei)], vec![Lit::f(f, bs[8])]))
                        .is_some()
                );
            }
            let mut max = Vec::new();
            while store.next(&ix, None, &mut max).is_some() {}
            for s in &mut store.clauses[dead_start..] {
                s.set_dead_for_test(true);
            }
        }

        let mut probe_dead = StopAtSink {
            run: &run,
            polls: Cell::new(0),
            stop_at: usize::MAX,
            cadence: Cell::new(0),
        };
        {
            let mut guard = Guard::new(&mut probe_dead);
            let mut found = Found::default();
            assert!(pred(&ix, &st_dead, f, cid_9, None, &mut found, &mut guard));
            assert_eq!(found.prods.len(), 1);
            assert_eq!(found.prods[0].0.len(), 9);
            for list in &found.prods[0].0 {
                assert_eq!(list.len(), 1);
            }
        }
        // Pass 1 walks 1,201 postings on j=8, Pass 2 recount (`count_cb`) walks 1,201,
        // and Pass 3 fill (`push_cb`) walks 1,201 -> at least 3 polls across all 3 passes.
        assert!(
            probe_dead.polls.get() >= 3,
            "expected polls across Pass 1, Pass 2 recount (j=8), and Pass 3 fill over dead tail, got {}",
            probe_dead.polls.get()
        );
        // Stop inside Pass 2 recount (poll 2) and inside Pass 3 fill (poll 3).
        for stop_at in [2usize, 3usize] {
            let mut stop_dead = StopAtSink {
                run: &run,
                polls: Cell::new(0),
                stop_at,
                cadence: Cell::new(0),
            };
            let mut guard = Guard::new(&mut stop_dead);
            let mut found = Found::default();
            let ok = pred(&ix, &st_dead, f, cid_9, None, &mut found, &mut guard);
            assert!(
                !ok,
                "expected dead-posting tail on j=8 to stop at poll {stop_at}"
            );
            assert!(found.prods.is_empty());
        }
    }
}

/// What [`pred_audit`] finds in one saturated context: the clauses, units and ground facts
/// that Pred gives again and the context does not already hold, with a description of the
/// first, how many replays of a received clause it made, and whether a replay stopped.
#[cfg(test)]
#[derive(Debug, Default)]
pub(super) struct PredAudit {
    /// clauses the replay stored that the context did not hold
    pub clauses: usize,
    /// units over `x` the replay derived
    pub units: usize,
    /// ground conclusions of an empty-core hypothetical context that the replay promoted
    /// to the root, which leave the context's store unchanged
    pub facts: usize,
    /// the Pred inferences the replay made, one per received clause and restriction or
    /// edge, and one per constants-only clause that item 1061's shared facts take as a
    /// ground side, so that a context with no eligible input counts zero here
    pub replayed: usize,
    /// whether a replay was refused, marked the context interrupted or passed the width
    /// limit, in which case the counts above say nothing about closure
    pub interrupted: bool,
    /// whether the context belongs to a run with the root, and to one that counts
    pub rooted: bool,
    pub counting: bool,
    pub first: Option<String>,
}

#[cfg(test)]
impl PredAudit {
    /// The conclusions the replay gave that the context did not hold.
    pub fn found(&self) -> usize {
        self.clauses + self.units + self.facts
    }
}

/// What the census of item 1220's lemmas found in one context after a saturation that
/// finished, for the tests of `rooted_lemma_tests`.
#[cfg(test)]
#[derive(Default, Debug, Clone)]
pub(super) struct LemmaCensus {
    pub rooted: bool,
    pub root: bool,
    /// whether the context is a query context, of a named class or of `owl:Thing`
    pub query: bool,
    /// the processed clauses that the census read; L2 reads every stored clause
    pub processed: usize,
    /// the processed clauses that are ground-bodied, `Stored::gbody`
    pub gbody: usize,
    /// the ground-bodied clauses whose head holds a literal over a successor term of a
    /// constant, which item 1250's second obligation is about when the context is not a
    /// query context
    pub fc_head_gbody: usize,
    /// the selected clauses with a maximal literal, among all of their maxima, that is an
    /// equality of x and a constant, which item 1220's Eq and Factor query case is about
    /// when the context is a query context; a count of shapes, not of Eq or Factor steps
    pub sel_eq_x: usize,
    /// lemma L2's violations: a body literal over a successor term of a constant
    pub fc_body: Vec<String>,
    /// the body literals of kind XL that mention x or y, which L2 excludes
    pub xy_body: usize,
    /// the clauses that hold them
    pub xy_bodies: Vec<String>,
    /// lemma L1's violations: flags that differ from those the body gives
    pub flags: Vec<String>,
}

/// The census of item 1220's lemmas L1 and L2 on the context `me`, read from its store
/// after a saturation that finished. L1 says that a clause of a context other than the root
/// that reached rule processing has `gbody` exactly when the cut or the selection is active
/// and its body holds a literal with neither x nor y, and `sel` exactly when the selection
/// is active and it does, and that no clause of the root has either. L2 says that no body
/// of a context other than the root holds a literal over a successor term `f_e(u)` of a
/// constant, and that every body literal of kind XL there is over constants alone. The
/// expected flags come from the literal views here, not from [`selected_always`], and L2
/// reads every stored clause, processed or not. The expected flags also take the arm from
/// the test's request and not from [`select_ground`] or [`ground_body_cut`].
#[cfg(test)]
pub(super) fn lemma_census(ix: &Index, me: Ex, st: &State, run: &DlRun) -> LemmaCensus {
    use super::dl_clause::{XLit, terms_of};
    let dx = dix(ix);
    let inv = |r: Role| dx.inv(ix, r);
    let root = dx.is_root(me);
    let mut c = LemmaCensus {
        rooted: dx.root.is_some(),
        root,
        query: query_of(ix, me).is_some(),
        ..LemmaCensus::default()
    };
    let Some(x) = dl(st) else {
        return c;
    };
    // the expected flags read the arm that the test requested and not the switches, so
    // that an arm the switches fail to apply also fails L1
    let arm =
        super::rooted_lemma_tests::requested_arm().expect("the census runs under a requested arm");
    let terms = |l: &Lit| terms_of(run.lits.view(*l, inv));
    let fc = |l: &Lit| {
        l.kind() == XL && {
            let (ts, n) = terms(l);
            ts[..n].iter().any(|t| matches!(t, RTerm::Fc(..)))
        }
    };
    for (i, s) in x.store.clauses.iter().enumerate() {
        let shown = || {
            format!(
                "ctx {me} {:?} -> {:?}",
                tr(ix, &run.lits, s.c.body()),
                tr(ix, &run.lits, s.c.head())
            )
        };
        if !root && c.rooted {
            for l in s.c.body() {
                if fc(l) {
                    c.fc_body.push(shown());
                } else if l.kind() == XL && !run.lits.view(*l, inv).is_ground() {
                    c.xy_body += 1;
                    c.xy_bodies.push(shown());
                }
            }
        }
        if !s.done {
            continue;
        }
        c.processed += 1;
        // a body literal of kind XL whose terms are all constants or successor terms of
        // constants, read from the literal's view
        let has = s.c.body().iter().any(|l| {
            l.kind() == XL && {
                let (ts, n) = terms(l);
                ts[..n]
                    .iter()
                    .all(|t| matches!(t, RTerm::C(_) | RTerm::Fc(..)))
            }
        });
        let want = if root || !c.rooted {
            (false, false)
        } else {
            (
                arm.select_ground && has,
                (arm.select_ground || arm.ground_body_cut) && has,
            )
        };
        if (s.sel, s.gbody) != want {
            c.flags.push(format!(
                "{}: (sel, gbody) {:?} where the body gives {want:?}",
                shown(),
                (s.sel, s.gbody)
            ));
        }
        if root || !c.rooted {
            continue;
        }
        if s.sel
            && x.store.maxes(i as u32).any(|m| {
                m.kind() == XL
                    && matches!(
                        run.lits.view(m, inv),
                        XLit::Eq(RTerm::X, RTerm::C(_)) | XLit::Eq(RTerm::C(_), RTerm::X)
                    )
            })
        {
            c.sel_eq_x += 1;
        }
        if s.gbody {
            c.gbody += 1;
            if s.c.head().iter().any(fc) {
                c.fc_head_gbody += 1;
            }
        }
    }
    c
}

/// The closure check of item 1229's lemma, for tests. After a saturation that finished,
/// Pred is made again on a copy of the context `me` with every clause that each successor
/// sent and every restriction that now reaches that successor, over `f_e(x)` and in a
/// rooted run along each edge over `f_e(u)`. A constants-only clause that item 1061's
/// shared facts take goes in as a ground side, as `pred_c` takes it. A context that the
/// late rules left without one of these inferences gets a stored clause, a unit or a
/// promoted ground fact that it did not hold, and a closed context gets none. The replay
/// runs in `iso`, a copy that [`DlRun::audit_copy`] made of the saturation's run, so that
/// its derivations, stores and interned literals leave the run unchanged. The check reads
/// only the clauses that reached `pred_in`, so it says nothing about a clause that a
/// successor never sent.
#[cfg(test)]
pub(super) fn pred_audit(ix: &Index, me: Ex, st: &State, iso: &DlRun) -> PredAudit {
    struct Rec<'a> {
        run: &'a DlRun,
        /// the root, when the context is not the root itself
        to_root: Option<Ex>,
        units: usize,
        facts: usize,
    }
    impl Sink for Rec<'_> {
        fn send(&mut self, to: Ex, c: Concl) {
            // `derive` sends a fresh promotion to the root once and records it in the
            // context's `promoted`, without storing a clause or a unit
            if matches!(c, Concl::RFact(_)) && Some(to) == self.to_root {
                self.facts += 1;
            }
        }
        fn me(&mut self, c: Concl) {
            if matches!(c, Concl::Sub(_)) {
                self.units += 1;
            }
        }
        fn dl(&self) -> &DlRun {
            self.run
        }
    }
    let dx = dix(ix);
    let root = dx.is_root(me);
    let mut audit = PredAudit {
        rooted: dx.root.is_some(),
        counting: dx.counting,
        ..PredAudit::default()
    };
    let Some(x) = dl(st).filter(|_| !st.bottom) else {
        return audit;
    };
    let pairs: Vec<(Ex, u32)> = x
        .pred_in
        .iter()
        .flat_map(|(&v, cids)| cids.iter().map(move |&cid| (v, cid)))
        .collect();
    let mut copy = st.clone();
    let stored = |st: &State| dl(st).map_or(0, |x| x.store.clauses.len());
    let stopped = |st: &State| st.interrupted || dl(st).is_some_and(|x| x.store.interrupted);
    let was = stopped(&copy);
    let before = stored(&copy);
    let mut out = Rec {
        run: iso,
        to_root: dx.root.filter(|_| !root),
        units: 0,
        facts: 0,
    };
    // a context that stopped before the check says nothing about closure either
    audit.interrupted = was;
    let mut first = None;
    for (v, cid) in pairs {
        let (shared, mark) = {
            let c = iso.table.get(cid);
            let cs = dx.root.is_some() && iso.shared_facts && constants_only(ix, dx, &iso.lits, c);
            (cs, cs && super::dl_root::is_marker(c))
        };
        let mut es = Vec::new();
        if !root && !shared {
            for_each_reaching(dx, &copy, v, |e| {
                if into_nominal(ix, e).is_none() {
                    es.push(e);
                }
                true
            });
        }
        let along: Vec<(Ex, u32)> = dl(&copy)
            .and_then(|x| x.root.as_deref())
            .map(|r| r.edges_to(v).to_vec())
            .unwrap_or_default();
        let ground = shared
            && !mark
            && (!along.is_empty() || !root && has_eligible_ordinary_edge(ix, dx, &copy, v));
        let n0 = stored(&copy) + out.units + out.facts;
        let mut refused = false;
        {
            let mut guard = Guard::new(&mut out);
            let mut found = Found {
                root,
                ..Found::default()
            };
            if shared {
                // item 1061's shared facts take the clause as a ground side when the
                // successor has an edge, and leave it pending at the root otherwise
                if ground {
                    found.rule = "predg";
                    let side = {
                        let c = iso.table.get(cid);
                        (c.body().to_vec(), c.head().to_vec())
                    };
                    let bytes = side_exact_bytes(side.0.len(), side.1.len());
                    if bytes.is_some_and(|b| found.reserve_one_admitted(1, b, &mut guard)) {
                        found.push(side);
                        guard.release_to(found.held_bytes());
                        audit.replayed += 1;
                    } else {
                        refused = true;
                    }
                }
            } else {
                for &e in &es {
                    audit.replayed += 1;
                    refused |= !pred(ix, &copy, e, cid, None, &mut found, &mut guard);
                }
                for &(e, u) in &along {
                    audit.replayed += 1;
                    refused |= !super::dl_root::root_pred(
                        ix, &copy, e, u, cid, None, &mut found, &mut guard,
                    );
                }
            }
            if !refused {
                if root {
                    drain_with_admitted(ix, &mut copy, found, &mut guard, &RootDerive);
                    // the census's copy applies none of the root's own conclusions, so the
                    // mark of an empty clause that the replay derived ends no later replay
                    // (item 1260)
                    iso.root_empty.store(false, Ordering::Relaxed);
                } else {
                    drain_admitted(ix, &mut copy, found, &mut guard);
                }
            }
        }
        if refused || !was && stopped(&copy) || iso.exhausted() {
            audit.interrupted = true;
        }
        if first.is_none() && stored(&copy) + out.units + out.facts > n0 {
            let c = iso.table.get(cid);
            first = Some(format!(
                "context {me}, successor {v}, restrictions {es:?}, edges {along:?}, clause {} → {}",
                tr(ix, &iso.lits, c.body()),
                tr(ix, &iso.lits, c.head())
            ));
        }
    }
    audit.clauses = stored(&copy) - before;
    audit.units = out.units;
    audit.facts = out.facts;
    audit.first = first;
    audit
}

#[cfg(test)]
mod nom_ix_tests {
    use super::NomIx;

    #[test]
    fn auxiliary_constants_number_each_depth_after_the_shallower_ones() {
        // three constants, roles 10 (bound 2) and 12 (bounds 1 and 3, so 3 letters)
        let n = NomIx::new(3, &[(10, 2), (12, 1), (12, 3)], 4);
        assert_eq!(n.first(), 3);
        assert_eq!(n.limit(), 4);
        assert_eq!((n.depth(0), n.depth(2), n.depth(3)), (0, 0, 1));
        // five letters: (10, 1), (10, 2), (12, 1), (12, 2), (12, 3)
        assert_eq!(n.child(0, 10, 1), Some(3));
        assert_eq!(n.child(0, 12, 3), Some(7));
        assert_eq!(n.child(2, 12, 3), Some(17));
        assert_eq!(n.child(0, 12, 4), None);
        let deep = n.child(17, 10, 1).unwrap();
        assert_eq!(n.depth(deep), 2);
        assert!(deep > 17);
        // a role without a bound and the index zero have no constant
        assert_eq!(n.child(0, 14, 1), None);
        assert_eq!(n.child(0, 10, 0), None);
        // the deepest constants are no parents
        let mut u = 0;
        for _ in 0..4 {
            u = n.child(u, 10, 1).unwrap();
        }
        assert_eq!(n.depth(u), 4);
        assert_eq!(n.child(u, 10, 1), None);
    }

    #[test]
    fn the_depth_bound_shrinks_to_the_id_space() {
        let n = NomIx::new(1 << 20, &[(10, 12)], 8);
        assert!(n.limit() < 8);
        assert!(n.limit() >= 1);
        let none = NomIx::new(1 << 30, &[(10, 2)], 4);
        assert_eq!(none.limit(), 0);
        assert_eq!(none.child(0, 10, 1), None);
        // an unused bound above AT_MOST_WIDEST does not shrink Λ for smaller bounds
        let wide = NomIx::new(3, &[(10, 1), (12, 1_000_000_000)], 4);
        assert_eq!(wide.limit(), 4);
        assert!(wide.child(0, 10, 1).is_some());
        assert_eq!(wide.child(0, 12, 1), None);
        // when even original constants pass NOM_IDS, no constant is treated as auxiliary
        let huge = NomIx::new((1 << 30) + 1, &[(10, 1)], 4);
        assert_eq!(huge.first(), u32::MAX);
        // an extreme depth override with width 1 is clamped to NOM_DEPTH_MAX
        let clamped = NomIx::new(1, &[(10, 1)], (1 << 30) - 1);
        assert_eq!(clamped.limit(), super::NOM_DEPTH_MAX);
        assert!(clamped.bytes() < 1024);
    }

    #[test]
    fn nom_ix_build_polls_cancellation_during_role_sort() {
        // 512 eligible entries across 64 distinct roles in descending order so that
        // sorting requires O(N log N) work, well above the linear non-sort passes.
        let n_distinct = 64u32;
        let repeats = 8u32;
        let n_entries = (n_distinct * repeats) as usize;
        let mut bounds = Vec::with_capacity(n_entries);
        for rep in 1..=repeats {
            for r in (0..n_distinct).rev() {
                bounds.push((r * 2 + 10, rep));
            }
        }
        let cap = 4u32;
        // Maximum ticks outside sorting: count (N) + copy (N) + dedup (N) + width (D)
        // + letters (D) + two base loops (2 * (cap + 1)).
        let non_sort_max = 3 * n_entries + 2 * n_distinct as usize + 2 * (cap as usize + 1);

        let mut total_ticks = 0usize;
        let built = NomIx::build::<()>(
            3,
            bounds.iter().copied(),
            cap,
            &mut |_| Ok(()),
            &mut |k| {
                total_ticks += k;
                Ok(())
            },
            || (),
        )
        .expect("uncancelled NomIx::build");
        // Deterministic ascending role order with max bound retained per role.
        assert_eq!(built.letters.len(), n_distinct as usize);
        for (i, &(q, off, max_n)) in built.letters.iter().enumerate() {
            assert_eq!(q, (i as u32) * 2 + 10);
            assert_eq!(off, (i as u32) * repeats);
            assert_eq!(max_n, repeats);
        }
        assert!(
            total_ticks > non_sort_max + 1500,
            "sorting 512 descending role bounds must poll tick (total={total_ticks}, non_sort_max={non_sort_max})"
        );

        // Stop strictly beyond all non-sort passes combined and well before completion:
        // this can only trip inside the ordering step.
        let stop_at = non_sort_max + 256;
        assert!(stop_at < total_ticks);
        let mut seen = 0usize;
        let res = NomIx::build::<()>(
            3,
            bounds.iter().copied(),
            cap,
            &mut |_| Ok(()),
            &mut |k| {
                seen += k;
                if seen >= stop_at { Err(()) } else { Ok(()) }
            },
            || (),
        );
        assert!(
            res.is_err(),
            "NomIx::build must cancel during role sorting at tick {stop_at} (saw {seen})"
        );
        assert_eq!(seen, stop_at, "cancellation must stop sorting promptly");

        // Also verify a stop immediately after the copy pass enters sorting.
        let early_stop = 2 * n_entries + 1;
        let mut early_seen = 0usize;
        let early_res = NomIx::build::<()>(
            3,
            bounds.iter().copied(),
            cap,
            &mut |_| Ok(()),
            &mut |k| {
                early_seen += k;
                if early_seen >= early_stop {
                    Err(())
                } else {
                    Ok(())
                }
            },
            || (),
        );
        assert!(early_res.is_err());
        assert_eq!(early_seen, early_stop);
    }

    #[test]
    fn algebraic_card_conditional_scratch_refuses_before_growth() {
        use super::super::dl_norm::{Allowed, normalize};
        use super::super::index::{Axioms, Interner};
        use super::*;
        use crate::model::Class;
        use std::cell::Cell;

        // Build an ontology with a wide conditional cardinality disjunction (128 disjuncts)
        // plus an active upper bound so `resolve_conditional_holders` must grow conditional
        // scratch (`clause_holders`, `unique_holders`, cloned `test_cons`).
        let mut src = String::from(
            "Prefix(:=<http://ex.org/>)\n\
             Prefix(owl:=<http://www.w3.org/2002/07/owl#>)\n\
             Ontology(\n\
             SubClassOf(:A ObjectMaxCardinality(99 :r owl:Thing))\n\
             SubClassOf(:A ObjectUnionOf(",
        );
        for i in 0..128 {
            src.push_str(&format!(" ObjectMinCardinality(100 :r :B{i})"));
        }
        src.push_str("))\n)");
        let doc = crate::ofn_read::parse(&src).unwrap();

        let mut it = Interner::new();
        let mut ax = Axioms::default();
        let kinds: Vec<_> = doc.axioms.iter().map(|a| &a.kind).collect();
        for kind in &kinds {
            super::super::index::normalize(kind, &mut it, &mut ax);
        }
        let (_, dl_ax) = normalize(
            &kinds,
            &mut it,
            &mut ax,
            None,
            &|| false,
            Allowed {
                counting: true,
                rooted: false,
                algebraic: true,
                ..Allowed::default()
            },
        )
        .unwrap()
        .unwrap();
        ax.dl = Some(Box::new(dl_ax));
        let ix = Index::build(&ax, &mut it, None, &|| false).unwrap();
        let card = dix(&ix)
            .card
            .as_deref()
            .expect("algebraic CardIx must be built");
        let a = it
            .class_ex(&Class::new("http://ex.org/A"))
            .expect("class A interned");

        // Populate context state `st` with the active max-cardinality holder and the 128-head
        // conditional clause directly from the indexed DL clauses.
        let mut st = State::default();
        st.subs.insert(a);
        for &h in card.by_holder.keys() {
            if card.by_holder.get(&h).is_some_and(|ids| {
                ids.iter().any(|&id| {
                    card.premises[id as usize].kind == super::super::dl_card::CardKind::Max
                })
            }) {
                st.subs.insert(h);
            }
        }
        let mut head_lits: Vec<Lit> = card
            .compact_min_holders
            .iter()
            .copied()
            .map(Lit::x)
            .collect();
        head_lits.sort_unstable();
        head_lits.dedup();
        assert!(
            head_lits.len() >= 128,
            "expected >=128 compact min holders, got {}",
            head_lits.len()
        );
        {
            let store = &mut ds(&mut st).store;
            assert!(store.add(Clause::new(Vec::new(), head_lits)).is_some());
        }

        use super::super::numeric::tests::{admit_add, admit_begin, admit_end, measure};

        struct CappedSink<'a> {
            run: &'a DlRun,
            cap: usize,
            held: Cell<usize>,
            peak: Cell<usize>,
            stopped: Cell<bool>,
            cadence: Cell<usize>,
        }
        impl Sink for CappedSink<'_> {
            fn send(&mut self, _: Ex, _: Concl) {}
            fn me(&mut self, _: Concl) {}
            fn dl(&self) -> &DlRun {
                self.run
            }
            fn reserve_data(&mut self, bytes: usize) -> bool {
                let next = self.held.get().saturating_add(bytes);
                if next > self.cap {
                    self.stopped.set(true);
                    return false;
                }
                self.held.set(next);
                if next > self.peak.get() {
                    self.peak.set(next);
                }
                admit_add(bytes as isize);
                true
            }
            fn release_data(&mut self, bytes: usize) {
                self.held.set(self.held.get().saturating_sub(bytes));
                admit_add(-(bytes as isize));
            }
            fn stopped(&self) -> bool {
                self.stopped.get()
            }
            fn go_on(&self) -> bool {
                !self.stopped.get()
            }
            fn meter_reads(&self) -> Option<&Cell<usize>> {
                Some(&self.cadence)
            }
        }

        // With a tight cap smaller than the 128-disjunct conditional scratch, `algebraic_card_run`
        // must refuse BEFORE growing conditional scratch, keep real heap peak <= cap with zero
        // unadmitted live bytes, and restore `found.extra_bytes() == 0`.
        let run = DlRun::new(false, Default::default());
        let cap = 512usize;
        let mut sink = CappedSink {
            run: &run,
            cap,
            held: Cell::new(0),
            peak: Cell::new(0),
            stopped: Cell::new(false),
            cadence: Cell::new(0),
        };
        let mut found = Found::default();
        admit_begin();
        let (outcome, measured) = measure(|| {
            let mut guard = Guard::new(&mut sink);
            let out = algebraic_card_run(&ix, card, &st, &mut found, &mut guard);
            assert_eq!(
                found.extra_bytes(),
                0,
                "found.extra_bytes must be restored on admission refusal"
            );
            assert_eq!(
                guard.bytes(),
                found.held_bytes(),
                "guard bytes must return to found.held_bytes after refusal"
            );
            out
        });
        let (_admitted, over) = admit_end();
        assert!(
            matches!(outcome, AlgebraicOutcome::Stopped),
            "tight cap={cap} must refuse conditional scratch growth"
        );
        assert!(sink.stopped.get());
        assert_eq!(
            sink.held.get(),
            0,
            "all reservations released after guard drop"
        );
        assert!(
            sink.peak.get() <= cap,
            "admitted peak {} must stay <= cap {cap}",
            sink.peak.get()
        );
        assert!(
            measured.peak <= cap,
            "measured heap peak {} exceeded cap {cap}",
            measured.peak
        );
        assert_eq!(
            over, 0,
            "{over} unadmitted live bytes during capped conditional scratch run"
        );
    }

    #[test]
    fn algebraic_card_small_solves_accumulate_and_bill_dl_work() {
        use super::super::dl_card::SolveHooks;
        use super::*;
        use std::cell::Cell;

        struct WorkBoundedSink<'a> {
            run: &'a DlRun,
            limit: usize,
            stopped: Cell<bool>,
            cadence: Cell<usize>,
        }
        impl Sink for WorkBoundedSink<'_> {
            fn send(&mut self, _: Ex, _: Concl) {}
            fn me(&mut self, _: Concl) {}
            fn dl(&self) -> &DlRun {
                self.run
            }
            fn worked(&mut self, n: usize) {
                self.run.count(n);
                if self.run.work() >= self.limit {
                    self.stopped.set(true);
                }
            }
            fn stopped(&self) -> bool {
                self.stopped.get()
            }
            fn go_on(&self) -> bool {
                !self.stopped.get()
            }
            fn meter_reads(&self) -> Option<&Cell<usize>> {
                Some(&self.cadence)
            }
        }

        // Each small solve only polls 3 reads (< WORK_READS = 16). With `read_mut` +
        // `finish_card_meter` carrying remainders in `DlRun::card_reads`, repeated small
        // solves must accumulate and trip `limit = 8` (at 8 * 16 = 128 reads => 43 solves).
        let run = DlRun::new(false, Default::default());
        let mut sink = WorkBoundedSink {
            run: &run,
            limit: 8,
            stopped: Cell::new(false),
            cadence: Cell::new(0),
        };
        let mut completed = 0usize;
        for _ in 0..80 {
            let mut guard = Guard::new(&mut sink);
            let meter = Meter::new(Bill::Work);
            let stopped_mid = {
                let mut hooks = GuardHooks {
                    guard: &mut guard,
                    meter: &meter,
                };
                hooks.poll_work(3)
            };
            let ok = !stopped_mid && finish_card_meter(meter, &mut guard);
            if !ok {
                break;
            }
            completed += 1;
        }
        assert!(
            sink.stopped.get(),
            "repeated small solves must accumulate reads and exhaust work bound"
        );
        assert!(
            run.work() >= 8,
            "expected billed dl_work >= 8, got {}",
            run.work()
        );
        assert!(
            completed < 50,
            "must stop promptly near 43 solves, completed={completed}"
        );
    }

    #[test]
    fn witness_product_charges_skipped_loops_and_stops_at_abstraction() {
        use super::*;
        use std::cell::Cell;

        struct WorkBoundedSink<'a> {
            run: &'a DlRun,
            limit: usize,
            stopped: Cell<bool>,
            cadence: Cell<usize>,
        }
        impl Sink for WorkBoundedSink<'_> {
            fn send(&mut self, _: Ex, _: Concl) {}
            fn me(&mut self, _: Concl) {}
            fn dl(&self) -> &DlRun {
                self.run
            }
            fn worked(&mut self, n: usize) {
                self.run.count(n);
                if self.run.work() >= self.limit {
                    self.stopped.set(true);
                }
            }
            fn stopped(&self) -> bool {
                self.stopped.get()
            }
            fn go_on(&self) -> bool {
                !self.stopped.get()
            }
            fn meter_reads(&self) -> Option<&Cell<usize>> {
                Some(&self.cadence)
            }
        }

        let run = DlRun::new(false, Default::default());
        let mut sink = WorkBoundedSink {
            run: &run,
            limit: 1,
            stopped: Cell::new(false),
            cadence: Cell::new(0),
        };
        let mut edges = Vec::new();
        let right = vec![0; METER_CHECK * 4];
        let meter = Meter::new(Bill::Work);
        assert_eq!(
            witness_product(&[0], &right, &mut edges, &meter, &mut Guard::new(&mut sink)),
            None
        );
        assert!(edges.is_empty());
        assert!(sink.stopped.get());

        sink.stopped.set(false);
        edges.resize(MAX_WITNESS_EDGES, (0, 1));
        let meter = Meter::new(Bill::Work);
        assert_eq!(
            witness_product(&[1], &right, &mut edges, &meter, &mut Guard::new(&mut sink)),
            Some(true)
        );
        assert_eq!(edges.len(), MAX_WITNESS_EDGES);
        assert_eq!(sink.cadence.get(), 2);
    }

    #[test]
    fn r3_p2_clause_already_covered_polls_bounded_spans() {
        use super::*;
        use std::cell::Cell;

        struct WorkBoundedSink<'a> {
            run: &'a DlRun,
            limit: usize,
            stopped: Cell<bool>,
            cadence: Cell<usize>,
        }
        impl Sink for WorkBoundedSink<'_> {
            fn send(&mut self, _: Ex, _: Concl) {}
            fn me(&mut self, _: Concl) {}
            fn dl(&self) -> &DlRun {
                self.run
            }
            fn worked(&mut self, n: usize) {
                self.run.count(n);
                if self.run.work() >= self.limit {
                    self.stopped.set(true);
                }
            }
            fn stopped(&self) -> bool {
                self.stopped.get()
            }
            fn go_on(&self) -> bool {
                !self.stopped.get()
            }
            fn meter_reads(&self) -> Option<&Cell<usize>> {
                Some(&self.cadence)
            }
        }

        let mut st = State::default();
        {
            let store = &mut ds(&mut st).store;
            for i in 0..1024u32 {
                let c = Clause::new(Vec::new(), vec![Lit::x(10 + i), Lit::x(2000 + i)]);
                assert!(store.add(c).is_some());
            }
        }
        let run = DlRun::new(false, Default::default());
        let mut sink = WorkBoundedSink {
            run: &run,
            limit: 1,
            stopped: Cell::new(false),
            cadence: Cell::new(0),
        };
        let mut guard = Guard::new(&mut sink);
        let meter = Meter::new(Bill::Work);
        let probe_head = [Lit::x(99_999)];
        let res = clause_already_covered(&st, &[], &probe_head, &meter, &mut guard);
        drop(guard);
        assert_eq!(
            res, None,
            "clause_already_covered must poll meter and stop promptly on large clause store"
        );
        assert!(sink.stopped.get());
    }

    #[test]
    fn algebraic_card_fractional_remainders_fold_across_activations_and_threads() {
        use super::super::{Classifier, Limits};
        use crate::ofn_read;

        // `:Seed` enables Tier D counting with `:r` in `card.tracked_roles`. Each independent
        // `:K{i}` carries only `∃r.Q`, so its activation triggers `algebraic_card` and meters
        // exactly 1 read (`< WORK_READS = 16`) with 0 other Tier D work. Crossing a work bound
        // above `w0` therefore happens ONLY by combining fractional remainders across separate
        // activations.
        let build_ontology = |count: usize| {
            let mut body = String::from(
                "Prefix(:=<http://ex.org/>)\n\
                 Prefix(owl:=<http://www.w3.org/2002/07/owl#>)\n\
                 Ontology(\n\
                 SubClassOf(:Seed ObjectUnionOf(:U :V))\n\
                 SubClassOf(:Seed ObjectMaxCardinality(1 :r :Q))\n",
            );
            for i in 0..count {
                body.push_str(&format!("SubClassOf(:K{i} ObjectSomeValuesFrom(:r :Q))\n"));
            }
            body.push_str(")\n");
            ofn_read::parse(&body).unwrap().axioms
        };

        let run_stats = |axioms: &[crate::model::Axiom],
                         threads: usize,
                         dl_steps: bool,
                         dl_work: Option<usize>| {
            let mut k = Classifier::of(axioms);
            k.classify(&Limits {
                threads,
                counting: true,
                dl_steps,
                dl_work,
                ..Limits::default()
            })
            .unwrap()
            .stats
        };

        let ax1 = build_ontology(1);
        let ax2 = build_ontology(2);
        let ax3 = build_ontology(3);
        let ax32 = build_ontology(32);

        let w1 = run_stats(&ax1, 1, true, None).dl_work;
        let w2 = run_stats(&ax2, 1, true, None).dl_work;
        let w3 = run_stats(&ax3, 1, true, None).dl_work;
        let s32_full = run_stats(&ax32, 1, true, None);
        let w32 = s32_full.dl_work;
        // At most one of `w2 - w1` or `w3 - w2` can cross a `WORK_READS = 16` boundary; the
        // minimum is the exact per-context work without folded fractional card remainders.
        let per_ctx = w2.saturating_sub(w1).min(w3.saturating_sub(w2));
        let without_folded = w1.saturating_add(31 * per_ctx);
        assert!(
            w32 > without_folded,
            "combining 1-read fractional remainders across 32 separate activations must fold \
             into extra dl_work units (w1={w1}, w2={w2}, w3={w3}, without_folded={without_folded}, \
             w32={w32})"
        );

        // Threshold equal to the non-folded total (`< w32`): crossed ONLY because fractional
        // remainders from separate activations were combined.
        let threshold = without_folded;
        let stepped_1_at_w32 = run_stats(&ax32, 1, true, Some(w32));
        assert!(
            !stepped_1_at_w32.dl_counting_over && !stepped_1_at_w32.dl_over_budget,
            "single-thread stepped run must finish within full folded bound {w32}: \
             {stepped_1_at_w32:?}"
        );
        assert_eq!(stepped_1_at_w32.dl_work, w32);

        let stepped_1_over = run_stats(&ax32, 1, true, Some(threshold));
        assert!(
            stepped_1_over.dl_counting_over && stepped_1_over.dl_over_budget,
            "stepped run must cross dl_work={threshold} after folding remainders: {stepped_1_over:?}"
        );
        for threads in [2, 4, 8] {
            let full_t = run_stats(&ax32, threads, true, Some(w32));
            assert!(
                !full_t.dl_counting_over && !full_t.dl_over_budget,
                "threads={threads} must finish within full folded bound {w32}: {full_t:?}"
            );
            assert_eq!(full_t.dl_work, w32, "threads={threads} dl_work");
            assert_eq!(
                full_t.dl_stored, s32_full.dl_stored,
                "threads={threads} dl_stored"
            );
            assert_eq!(
                full_t.conclusions, s32_full.conclusions,
                "threads={threads} conclusions"
            );

            let over_t = run_stats(&ax32, threads, true, Some(threshold));
            assert!(
                over_t.dl_counting_over && over_t.dl_over_budget,
                "threads={threads} must also trip bound {threshold}: {over_t:?}"
            );
        }

        let unstepped_full = run_stats(&ax32, 1, false, None);
        assert!(
            !unstepped_full.dl_counting_over && !unstepped_full.dl_over_budget,
            "non-stepped unbounded run must finish: {unstepped_full:?}"
        );
        assert_eq!(
            unstepped_full.dl_work, w32,
            "non-stepped run must fold the same fractional solver work as stepped run"
        );
        let unstepped_over = run_stats(&ax32, 1, false, Some(threshold));
        assert!(
            unstepped_over.dl_counting_over && unstepped_over.dl_over_budget,
            "non-stepped run must retain fractional solver work and trip dl_work={threshold}: \
             {unstepped_over:?}"
        );
    }

    /// Unrooted Tier D `on_rl` uses `for_each_over_metered` so dead-clause misses in `by_f[f]`
    /// are billed and stop promptly when `out.go_on()` returns `false`.
    #[test]
    fn unrooted_rdis_uses_metered_store_traversal_over_dead_misses() {
        use crate::classify::dl_norm;
        use crate::classify::dl_rules::{Clause, Found, Lit, METER_CHECK, ds, on_rl};
        use crate::classify::index::{Axioms, Index, Interner, Node, RoleName, role_disjoint_pair};
        use crate::classify::saturate::{Guard, State};
        use crate::model::{Class, ObjectProperty};

        let mut it = Interner::new();
        let r = it.role(RoleName::Object(ObjectProperty::new("urn:rdis:r")));
        let s = it.role(RoleName::Object(ObjectProperty::new("urn:rdis:s")));
        let c = it.class(&Class::new("urn:rdis:C"));
        let f = it.node(Node::Exist(r, c));
        let mut ax = Axioms::default();
        let mut dl_ax = dl_norm::DlAx {
            counting: true,
            ..Default::default()
        };
        dl_ax.rdis.push(role_disjoint_pair(r, s));
        ax.dl = Some(Box::new(dl_ax));
        let ix = Index::build(&ax, &mut it, None, &|| false).unwrap();

        let mut st = State::default();
        let store = &mut ds(&mut st).store;
        // Populate `by_f[f]` with > METER_CHECK dead clauses (pure misses for `store.over(f)`).
        let dead_count = METER_CHECK * 4 + 16;
        for k in 0..dead_count {
            let a = it.class(&Class::new(format!("urn:rdis:d{k}")));
            assert!(
                store
                    .add(Clause::new(vec![Lit::x(a)], vec![Lit::rl(f, s)]))
                    .is_some()
            );
            let id = store.clauses.len() - 1;
            store.clauses[id].set_dead_for_test(true);
            store.by_f.entry(f).or_default().push(id as u32);
        }

        struct StopSink {
            run: super::DlRun,
            checks: std::cell::Cell<usize>,
        }
        impl super::Sink for StopSink {
            fn me(&mut self, _: super::Concl) {}
            fn send(&mut self, _: super::Ex, _: super::Concl) {}
            fn dl(&self) -> &super::DlRun {
                &self.run
            }
            fn go_on(&self) -> bool {
                self.checks.set(self.checks.get() + 1);
                false
            }
        }
        let mut out = StopSink {
            run: super::DlRun::default(),
            checks: std::cell::Cell::new(0),
        };
        let prem = (vec![], vec![]);
        let mut found = Found::default();
        let ok = on_rl(&ix, &st, f, r, &prem, &mut found, &mut Guard::new(&mut out));
        assert!(
            !ok,
            "unrooted rdis traversal over dead misses in by_f must poll and stop cleanly"
        );
        assert!(
            out.checks.get() >= 1,
            "unrooted rdis traversal must poll out.go_on() over dead misses"
        );
        assert!(found.one.is_empty());
    }
}
