//! The context clauses of roadmap item 603's Tier D: their literals, the context order, the
//! run's table of the clauses that contexts send one another, and a context's clause store
//! with its indexes and the elimination of subsumed clauses.
//!
//! A context clause `Γ → Δ` (JAIR 2018, Definition 1) has a body of atoms over the context's
//! variable x and of role atoms that relate x to its predecessor y, and a head of literals
//! over x, y and the successor terms `f_e(x)`, one function symbol for each existential
//! restriction e of the index. A role literal stands for its role's closure under the
//! role hierarchy, which is closed under inverses: `RY(s)` in a body says that y reaches x by
//! a role below s, and `RF(e)` in a head that x reaches `f_e(x)` by e's role.
//!
//! The context order (Definition 3, with condition C2 of Theorem 9 in every context): the
//! literals over y are greater than none; a named class over x is above only itself over y,
//! and named classes are mutually incomparable, so that every context's query atoms are
//! smallest; the other atoms over x are above every named one and ordered by id; and the
//! literals over successor terms are above every literal over x, ordered by function symbol,
//! with `RF` above `F` within one symbol, and `F` literals by atom.

mod subsumption;
use subsumption::{HotPosting, RetirementPlan, Scan};

use super::index::{Ex, Index, Node, Role};
use super::saturate::Sink;
#[cfg(test)]
use super::saturate::table_bytes;
use rustc_hash::{FxHashMap, FxHashSet};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};

/// Bucket count of a hashbrown table with `capacity` usable slots.
#[inline]
fn hash_buckets(capacity: usize) -> Option<usize> {
    if capacity == 0 {
        Some(0)
    } else if capacity < 4 {
        Some(4)
    } else if capacity < 8 {
        Some(8)
    } else {
        capacity
            .checked_mul(8)?
            .checked_div(7)?
            .checked_next_power_of_two()
    }
}

/// Control-byte SIMD group width of hashbrown on the current target: 16 bytes with SSE2 or
/// AArch64 NEON, 8 bytes on other 64-bit targets, and 4 bytes on other 32-bit targets.
const HASH_GROUP_WIDTH: usize = if cfg!(any(
    target_feature = "sse2",
    target_arch = "x86_64",
    target_arch = "aarch64"
)) {
    16
} else if cfg!(target_pointer_width = "64") {
    8
} else {
    4
};

/// Allocation size of a hashbrown table with `buckets` slots of `entry_size` bytes plus
/// its control bytes and group clone trailer.
#[inline]
fn table_layout_bytes(buckets: usize, entry_size: usize) -> Option<usize> {
    if buckets == 0 {
        return Some(0);
    }
    let data = buckets.checked_mul(entry_size)?;
    let align_mask = HASH_GROUP_WIDTH - 1;
    let ctrl_offset = data.checked_add(align_mask)? & !align_mask;
    ctrl_offset
        .checked_add(buckets)?
        .checked_add(HASH_GROUP_WIDTH)
}

/// Exact heap allocation size of a `FxHashMap`/`FxHashSet` with `capacity` slots of
/// `entry_size` bytes, returning `None` on arithmetic overflow.
#[inline]
pub(super) fn checked_hash_table_bytes(capacity: usize, entry_size: usize) -> Option<usize> {
    hash_buckets(capacity).and_then(|b| table_layout_bytes(b, entry_size))
}

/// Exact heap allocation size of a `FxHashMap`/`FxHashSet` with `capacity` slots of
/// `entry_size` bytes.
#[inline]
pub(crate) fn hash_table_bytes(capacity: usize, entry_size: usize) -> usize {
    checked_hash_table_bytes(capacity, entry_size).unwrap_or(usize::MAX)
}

/// Allocation size of the next hashbrown table when a table at `capacity` rehashes.
#[inline]
pub(crate) fn next_hash_table_bytes(capacity: usize, entry_size: usize) -> Option<usize> {
    let cur = hash_buckets(capacity)?;
    let next = if cur == 0 { 4 } else { cur.checked_mul(2)? };
    table_layout_bytes(next, entry_size)
}

/// Upper bound on peak new-table allocation when inserting `add` new keys into a hashbrown
/// table with current `len`, usable capacity `usable_cap` (`items + growth_left`), and
/// physical table capacity `phys_cap` (high-water `capacity()` of the live backing table,
/// which stays unchanged when in-place `remove`/`retain` leaves tombstones).
pub(super) fn hash_table_grow_bound_with_phys(
    len: usize,
    usable_cap: usize,
    phys_cap: usize,
    add: usize,
    entry_size: usize,
) -> Option<usize> {
    if add == 0 {
        return Some(0);
    }
    let end = len.checked_add(add)?;
    if end <= usable_cap {
        return Some(0);
    }
    let cur = hash_buckets(phys_cap.max(usable_cap))?;
    let next = if cur == 0 { 4 } else { cur.checked_mul(2)? };
    let target = hash_buckets(end)?.max(next);
    let full = table_layout_bytes(target, entry_size)?;
    if target > next {
        full.checked_add(table_layout_bytes(target / 2, entry_size)?)
    } else {
        Some(full)
    }
}

/// Upper bound on peak new-table allocation when inserting `add` new keys into a hashbrown
/// table with current `len` and `cap` (when no tombstones lowered `cap` below physical size).
pub(super) fn hash_table_grow_bound(
    len: usize,
    cap: usize,
    add: usize,
    entry_size: usize,
) -> Option<usize> {
    hash_table_grow_bound_with_phys(len, cap, cap, add, entry_size)
}

/// Next capacity of a `Vec<T>` when `len == cap` (matching `alloc::raw_vec` growth).
#[inline]
pub(super) fn next_vec_cap(cap: usize, elem_size: usize) -> Option<usize> {
    let min_cap = if elem_size == 1 {
        8
    } else if elem_size <= 1024 {
        4
    } else {
        1
    };
    if cap == 0 {
        Some(min_cap)
    } else {
        cap.checked_mul(2).map(|doubled| doubled.max(min_cap))
    }
}

/// Upper bound on the new buffer allocation when pushing one element to `v` (0 when spare
/// capacity remains, full new buffer size when reallocating).
#[inline]
pub(super) fn vec_grow_bound<T>(v: &Vec<T>) -> Option<usize> {
    if v.len() < v.capacity() {
        Some(0)
    } else {
        next_vec_cap(v.capacity(), std::mem::size_of::<T>())?.checked_mul(std::mem::size_of::<T>())
    }
}

/// Pushes `x` to `v` and returns the exact retained capacity increase in bytes.
#[inline]
pub(super) fn vec_push_delta<T>(v: &mut Vec<T>, x: T) -> usize {
    let before = v.capacity();
    v.push(x);
    (v.capacity() - before) * std::mem::size_of::<T>()
}

/// Upper bound on peak allocation when inserting `x` into `set` (0 when already present or
/// spare capacity remains).
#[inline]
pub(super) fn set_insert_bound<T: Eq + std::hash::Hash>(s: &FxHashSet<T>, x: &T) -> Option<usize> {
    if s.contains(x) || s.len() < s.capacity() {
        Some(0)
    } else {
        next_hash_table_bytes(s.capacity(), std::mem::size_of::<T>())
    }
}

/// Inserts `x` into `set` and returns `Some(delta_bytes)` when `x` was new, `None` when
/// already present.
#[inline]
pub(super) fn set_insert_delta<T: Eq + std::hash::Hash>(
    s: &mut FxHashSet<T>,
    x: T,
) -> Option<usize> {
    let before = s.capacity();
    if !s.insert(x) {
        return None;
    }
    let sz = std::mem::size_of::<T>();
    Some(hash_table_bytes(s.capacity(), sz).saturating_sub(hash_table_bytes(before, sz)))
}

/// Upper bound on peak allocation when pushing one element into `m.entry(k).or_default()`.
pub(super) fn map_vec_push_bound<K: Eq + std::hash::Hash, T>(
    m: &FxHashMap<K, Vec<T>>,
    k: &K,
) -> Option<usize> {
    if let Some(v) = m.get(k) {
        vec_grow_bound(v)
    } else {
        let map_grow = if m.len() >= m.capacity() {
            next_hash_table_bytes(m.capacity(), std::mem::size_of::<(K, Vec<T>)>())?
        } else {
            0
        };
        let vec_alloc =
            next_vec_cap(0, std::mem::size_of::<T>())?.checked_mul(std::mem::size_of::<T>())?;
        map_grow.checked_add(vec_alloc)
    }
}

/// Pushes `x` into `m.entry(k).or_default()` and returns exact retained byte growth.
#[inline]
pub(super) fn map_vec_push<K: Eq + std::hash::Hash, T>(
    m: &mut FxHashMap<K, Vec<T>>,
    k: K,
    x: T,
) -> usize {
    let entry = std::mem::size_of::<(K, Vec<T>)>();
    let before_table = hash_table_bytes(m.capacity(), entry);
    let v = m.entry(k).or_default();
    let list_delta = vec_push_delta(v, x);
    hash_table_bytes(m.capacity(), entry).saturating_sub(before_table) + list_delta
}

/// Pushes `x` into `m.entry(k).or_default()` unless it is already the last element, and
/// returns exact retained byte growth.
#[inline]
pub(super) fn map_vec_push_dedup<K: Eq + std::hash::Hash, T: PartialEq>(
    m: &mut FxHashMap<K, Vec<T>>,
    k: K,
    x: T,
) -> usize {
    let entry = std::mem::size_of::<(K, Vec<T>)>();
    let before_table = hash_table_bytes(m.capacity(), entry);
    let v = m.entry(k).or_default();
    if v.last() == Some(&x) {
        return hash_table_bytes(m.capacity(), entry).saturating_sub(before_table);
    }
    let list_delta = vec_push_delta(v, x);
    hash_table_bytes(m.capacity(), entry).saturating_sub(before_table) + list_delta
}

/// Exact retained bytes of a `FxHashMap<K, Vec<T>>` (table + inner vector capacities).
pub(super) fn map_vec_bytes<K, T>(m: &FxHashMap<K, Vec<T>>) -> usize {
    map_vec_bytes_poll(m, &mut |_| Ok::<(), std::convert::Infallible>(()))
        .unwrap_or_else(|e| match e {})
}

/// Cooperatively polled variant of [`map_vec_bytes`], ticking `tick` for each map entry.
pub(super) fn map_vec_bytes_poll<K, T, E>(
    m: &FxHashMap<K, Vec<T>>,
    tick: &mut impl FnMut(usize) -> Result<(), E>,
) -> Result<usize, E> {
    let mut total = hash_table_bytes(m.capacity(), std::mem::size_of::<(K, Vec<T>)>());
    for v in m.values() {
        tick(1)?;
        total += v.capacity() * std::mem::size_of::<T>();
    }
    Ok(total)
}

/// One literal, packed: its kind in the top three bits, a function symbol in the next 29,
/// and an atom, a role or a term in the low 32. The packed order sorts a clause's literals.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub struct Lit(u64);

const KIND_SHIFT: u32 = 61;
/// `A(y)`
pub const Y: u64 = 0;
/// `s(y, x)`: in a body read through the hierarchy, in a head the role itself
pub const RY: u64 = 1;
/// `A(x)`
pub const X: u64 = 2;
/// `A(f(x))`
pub const F: u64 = 3;
/// `s(x, f(x))`, read through the hierarchy when it is a premise
pub const RL: u64 = 4;
/// `f(x) ≈ t`, with t a smaller successor term, x or y
pub const EQ: u64 = 5;
/// `f(x) ≉ t`, with t a smaller successor term, x or y
pub const NE: u64 = 6;
/// A literal of a rooted run that the six forms above cannot hold, by its id in the run's
/// [`Lits`]: one that mentions a constant, a loop `s(x, x)`, or an equality of x and y.
pub const XL: u64 = 7;

/// A term an equality relates to a successor term: the predecessor y, the context's own
/// element x, or a successor term `g(x)`, coded as 0 for y, 1 for x and `g + 1`, so that
/// the code orders the terms `y < x < g(x)`. No existential restriction has the id of
/// `owl:Thing`, 0, so `g + 1` is never 1. A run without the root packs `f(x) ≈ x` this
/// way when it counts the current element as its own neighbour (item 1450). A rooted run
/// keeps that equality in the general form, and `x ≈ y` is never packed.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub enum Term {
    Y,
    X,
    Fun(Ex),
}

impl Term {
    #[inline]
    fn code(self) -> u32 {
        match self {
            Term::Y => 0,
            Term::X => 1,
            Term::Fun(g) => {
                debug_assert_ne!(g, super::index::TOP, "a successor term of owl:Thing");
                g + 1
            }
        }
    }
    #[inline]
    fn of(code: u32) -> Term {
        match code {
            0 => Term::Y,
            1 => Term::X,
            _ => Term::Fun(code - 1),
        }
    }
}

/// What a literal of an equality between two terms is: a literal, or true or false
/// because the terms are the same.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Made {
    Lit(Lit),
    True,
    False,
}

impl Lit {
    /// The literal's bit of a signature, a union of such bits that a subset's union is
    /// within.
    #[inline]
    pub(super) fn sig_bit(self) -> u64 {
        1 << (self.0.wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 58)
    }
    #[inline]
    pub fn y(a: Ex) -> Lit {
        Lit((Y << KIND_SHIFT) | a as u64)
    }
    #[inline]
    pub fn ry(s: Role) -> Lit {
        Lit((RY << KIND_SHIFT) | s as u64)
    }
    #[inline]
    pub fn x(a: Ex) -> Lit {
        Lit((X << KIND_SHIFT) | a as u64)
    }
    #[inline]
    pub fn f(e: Ex, a: Ex) -> Lit {
        debug_assert!(e < 1 << 29);
        Lit((F << KIND_SHIFT) | ((e as u64) << 32) | a as u64)
    }
    /// `s(x, f(x))`
    #[inline]
    pub fn rl(f: Ex, s: Role) -> Lit {
        debug_assert!(f < 1 << 29);
        Lit((RL << KIND_SHIFT) | ((f as u64) << 32) | s as u64)
    }
    fn pair(kind: u64, a: Term, b: Term) -> Made {
        let (hi, lo) = if a >= b { (a, b) } else { (b, a) };
        match hi {
            _ if a == b => {
                if kind == EQ {
                    Made::True
                } else {
                    Made::False
                }
            }
            Term::Fun(f) => {
                debug_assert!(f < 1 << 29);
                Made::Lit(Lit((kind << KIND_SHIFT)
                    | ((f as u64) << 32)
                    | lo.code() as u64))
            }
            // both y
            Term::Y => unreachable!("two different terms of which y is the greater"),
            Term::X => unreachable!("x and y have no packed equality"),
        }
    }
    /// Whether the equality or inequality of `a` and `b` has a packed form: one of the
    /// terms is a successor term, or they are the same term.
    #[inline]
    pub fn packs(a: Term, b: Term) -> bool {
        a == b || matches!(a, Term::Fun(_)) || matches!(b, Term::Fun(_))
    }
    /// `a ≈ b`, oriented with the greater term first
    #[inline]
    pub fn eq(a: Term, b: Term) -> Made {
        Lit::pair(EQ, a, b)
    }
    /// `a ≉ b`, oriented with the greater term first
    #[inline]
    pub fn ne(a: Term, b: Term) -> Made {
        Lit::pair(NE, a, b)
    }
    #[inline]
    pub fn kind(self) -> u64 {
        self.0 >> KIND_SHIFT
    }
    /// the atom, or the role of an `RY` or `RL` literal
    #[inline]
    pub fn atom(self) -> u32 {
        self.0 as u32
    }
    /// the function symbol of a literal over a successor term
    #[inline]
    pub fn fun(self) -> Ex {
        ((self.0 >> 32) & ((1 << 29) - 1)) as Ex
    }
    /// the smaller term of an equality or inequality
    #[inline]
    pub fn term(self) -> Term {
        Term::of(self.atom())
    }
    /// The key of the total order on the literals over successor terms, which is the
    /// lexicographic path order with the function symbols above the predicates: the
    /// greatest function symbol, then `RL ≻ F ≻ NE ≻ EQ`, then the role, the atom or
    /// the smaller term.
    #[inline]
    fn succ_key(self) -> (Ex, u8, u32) {
        let k = match self.kind() {
            EQ => 0,
            NE => 1,
            F => 2,
            _ => 3,
        };
        (self.fun(), k, self.atom())
    }
    /// The literal of a rooted run with id `id` in the run's [`Lits`].
    #[inline]
    pub(super) fn xl(id: u32) -> Lit {
        Lit((XL << KIND_SHIFT) | id as u64)
    }
    /// The id in the run's [`Lits`] of a literal of kind [`XL`].
    #[inline]
    pub fn xid(self) -> u32 {
        debug_assert_eq!(self.kind(), XL);
        self.0 as u32
    }
}

/// A term of a rooted run: the context's variable x, the predecessor y, a successor term
/// `f_e(x)`, a constant, or a successor term `f_e(u)` of a constant in the root context.
/// Constants are numbered by the index's individuals and then those the run makes for its
/// own encoding. The derived order is only the canonical order of a literal's terms.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub enum RTerm {
    X,
    Y,
    Fx(Ex),
    C(u32),
    Fc(Ex, u32),
}

/// A literal of a rooted run in its general form: an atom `B(t)`, a role atom `S(s, t)`, an
/// equality or an inequality. Two terms of an equality or a role atom are kept in a
/// canonical order, a role atom's by its inverse, so that one literal has one form.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum XLit {
    Atom(Ex, RTerm),
    Role(Role, RTerm, RTerm),
    Eq(RTerm, RTerm),
    Ne(RTerm, RTerm),
}

impl XLit {
    /// The canonical form: an equality's terms and a role atom's in order, the role atom
    /// read by the inverse role when it swaps them, which `inv` gives, and a loop by the
    /// smaller of the role and its inverse.
    pub fn canon(self, inv: impl Fn(Role) -> Option<Role>) -> XLit {
        match self {
            XLit::Role(s, a, b) if a > b => match inv(s) {
                Some(i) => XLit::Role(i, b, a),
                None => self,
            },
            XLit::Role(s, a, b) if a == b => match inv(s) {
                Some(i) if i < s => XLit::Role(i, a, b),
                _ => self,
            },
            XLit::Eq(a, b) if a > b => XLit::Eq(b, a),
            XLit::Ne(a, b) if a > b => XLit::Ne(b, a),
            _ => self,
        }
    }

    /// Distinct endpoints eligible for decreasing substitution in a ground body guard.
    pub(super) fn guard_constants(self) -> [Option<u32>; 2] {
        use RTerm::C;
        match self {
            XLit::Atom(_, C(a)) => [Some(a), None],
            XLit::Role(_, C(a), C(b)) | XLit::Eq(C(a), C(b)) => [Some(a), (a != b).then_some(b)],
            _ => [None, None],
        }
    }

    /// Whether the literal is ground: its terms are constants.
    pub fn is_ground(self) -> bool {
        let (ts, n) = terms_of(self);
        ts[..n].iter().all(|t| matches!(t, RTerm::C(_)))
    }
}

/// The literals of a rooted run that the packed forms cannot hold, interned: a literal of
/// kind [`XL`] holds its id here. Entries never move, so a worker reads one without a lock,
/// and only a new literal takes the lock of the map.
#[derive(Default)]
pub struct Lits {
    ids: parking_lot::Mutex<FxHashMap<XLit, u32>>,
    recs: Segs<XLit>,
    next: AtomicU32,
    /// Exact total bytes of the map and segments (updated by every insertion).
    bytes: AtomicUsize,
    /// Bytes added by un-admitted [`Lits::lit`] insertions (or carried from an earlier run),
    /// counted by [`super::dl_rules::DlRun::bytes`]. Admitted insertions via
    /// [`Lits::lit_admitted`] / [`admit_lit`] keep their bytes inside `Run::memory` so live
    /// memory checks never observe a two-counter transfer double count.
    unadmitted_bytes: AtomicUsize,
}

#[cfg(test)]
thread_local! {
    pub(super) static BEFORE_LIT_REVALIDATE: std::cell::RefCell<Option<std::sync::Arc<std::sync::Barrier>>> =
        const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
fn before_lit_revalidate() {
    let barrier = BEFORE_LIT_REVALIDATE.with(|slot| slot.borrow().clone());
    if let Some(b) = barrier {
        b.wait();
    }
}

/// Checks whether `l` can be packed or simplified without touching the interner.
#[inline]
fn packed_xlit(l: XLit, inv: impl Fn(Role) -> Option<Role> + Copy) -> Option<Made> {
    use RTerm::*;
    match l {
        XLit::Atom(a, X) => Some(Made::Lit(Lit::x(a))),
        XLit::Atom(a, Y) => Some(Made::Lit(Lit::y(a))),
        XLit::Atom(a, Fx(e)) => Some(Made::Lit(Lit::f(e, a))),
        XLit::Role(s, Y, X) => Some(Made::Lit(Lit::ry(s))),
        XLit::Role(s, X, Y) => inv(s).map(|i| Made::Lit(Lit::ry(i))),
        XLit::Role(s, X, Fx(f)) => Some(Made::Lit(Lit::rl(f, s))),
        XLit::Role(s, Fx(f), X) => inv(s).map(|i| Made::Lit(Lit::rl(f, i))),
        XLit::Eq(a, b) if a == b => Some(Made::True),
        XLit::Ne(a, b) if a == b => Some(Made::False),
        XLit::Eq(a, b) => packed_pair(EQ, a, b).map(Made::Lit),
        XLit::Ne(a, b) => packed_pair(NE, a, b).map(Made::Lit),
        _ => None,
    }
}

/// Shared admission-and-revalidate loop for [`Lits::lit_admitted`] and [`admit_lit`]. Caller
/// callbacks (`out.admit_dl`, `out.stopped`, `out.commit_dl`) always run outside `ids.lock()`.
fn lit_admitted_loop<S: Sink>(
    try_insert: impl Fn(&S, usize) -> Result<(Made, usize), Option<usize>>,
    out: &mut S,
) -> Option<Made> {
    let mut guard = super::saturate::DlGuard::new(out);
    loop {
        if guard.stopped() {
            return None;
        }
        match try_insert(guard.sink(), guard.bytes()) {
            Ok((made, grown)) => {
                guard.commit(grown);
                return Some(made);
            }
            Err(None) => {
                guard.speculative_overflow();
                return None;
            }
            Err(Some(need)) => {
                debug_assert!(need > guard.bytes());
                let add = need - guard.bytes();
                if !guard.admit_add(add) {
                    return None;
                }
                #[cfg(test)]
                before_lit_revalidate();
            }
        }
    }
}

/// Interns `l` in `out.dl().lits`, pre-admitting and revalidating any hash-table rehash or
/// segment allocation against `out` before growing `Lits`. Returns `None` when the run stops
/// or refuses the growth, publishing neither a literal nor a retained allocation.
#[inline]
pub fn admit_lit<S: Sink>(
    l: XLit,
    inv: impl Fn(Role) -> Option<Role> + Copy,
    out: &mut S,
) -> Option<Made> {
    if out.stopped() {
        return None;
    }
    if let Some(m) = packed_xlit(l, inv) {
        return Some(m);
    }
    let canon = l.canon(inv);
    lit_admitted_loop(
        |sink, budget| sink.dl().lits.lit_try_insert_canon(canon, budget),
        out,
    )
}

#[cfg_attr(
    not(test),
    expect(dead_code, reason = "the rooted rules of item 603 phase 6 make it")
)]
impl Lits {
    /// Looks up `l` without allocating or mutating the interner, returning `Some(lit)` when
    /// it packs or is already interned.
    pub fn get(&self, l: XLit, inv: impl Fn(Role) -> Option<Role> + Copy) -> Option<Lit> {
        if let Some(m) = packed_xlit(l, inv) {
            return match m {
                Made::Lit(l) => Some(l),
                Made::True | Made::False => None,
            };
        }
        let l = l.canon(inv);
        self.ids.lock().get(&l).copied().map(Lit::xl)
    }

    /// The literal of `l`, packed when one of the six packed forms holds it and interned
    /// otherwise, or true or false for an equality or inequality of a term with itself.
    /// `inv` gives a role's inverse.
    pub fn lit(&self, l: XLit, inv: impl Fn(Role) -> Option<Role> + Copy) -> Made {
        if let Some(m) = packed_xlit(l, inv) {
            return m;
        }
        let l = l.canon(inv);
        let mut ids = self.ids.lock();
        let cap = ids.capacity();
        let mut seg_grown = 0usize;
        let id = *ids.entry(l).or_insert_with(|| {
            let id = self.next.fetch_add(1, Ordering::Relaxed);
            let (slot, g) = self.recs.slot_with_delta(id);
            seg_grown = g;
            let _ = slot.set(l);
            id
        });
        let entry = std::mem::size_of::<(XLit, u32)>();
        let map_grown =
            hash_table_bytes(ids.capacity(), entry).saturating_sub(hash_table_bytes(cap, entry));
        let grown = seg_grown + map_grown;
        if grown > 0 {
            self.bytes.fetch_add(grown, Ordering::Relaxed);
            self.unadmitted_bytes.fetch_add(grown, Ordering::Relaxed);
        }
        Made::Lit(Lit::xl(id))
    }

    /// Attempts to look up or insert canonical `l` under `self.ids.lock()` without exceeding
    /// `budget` bytes of peak growth. Returns `Ok((made, grown))` when found or inserted, or
    /// `Err(Some(need))` (`Err(None)` on overflow) without inserting or allocating when
    /// `need > budget`.
    fn lit_try_insert_canon(&self, l: XLit, budget: usize) -> Result<(Made, usize), Option<usize>> {
        let entry = std::mem::size_of::<(XLit, u32)>();
        let mut ids = self.ids.lock();
        if let Some(&id) = ids.get(&l) {
            return Ok((Made::Lit(Lit::xl(id)), 0));
        }
        let map_grow = if ids.len() >= ids.capacity() {
            next_hash_table_bytes(ids.capacity(), entry)
        } else {
            Some(0)
        };
        let next_id = self.next.load(Ordering::Relaxed);
        let seg_grow = self.recs.next_seg_bytes(next_id);
        let Some(need) = map_grow.and_then(|m| m.checked_add(seg_grow)) else {
            return Err(None);
        };
        if need > budget {
            return Err(Some(need));
        }
        let cap = ids.capacity();
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        debug_assert_eq!(id, next_id);
        let (slot, seg_grown) = self.recs.slot_with_delta(id);
        let _ = slot.set(l);
        ids.insert(l, id);
        let map_grown =
            hash_table_bytes(ids.capacity(), entry).saturating_sub(hash_table_bytes(cap, entry));
        let grown = seg_grown + map_grown;
        debug_assert!(
            grown <= budget,
            "Lits growth {grown} exceeded revalidated budget {budget}"
        );
        if grown > 0 {
            self.bytes.fetch_add(grown, Ordering::Relaxed);
        }
        Ok((Made::Lit(Lit::xl(id)), grown))
    }

    /// [`Lits::lit`], pre-admitting and revalidating any hash-table rehash or new segment
    /// allocation against `out` before growing `self`. Returns `None` when the run stops or
    /// refuses the growth, publishing neither a literal nor a retained allocation.
    pub fn lit_admitted<S: Sink>(
        &self,
        l: XLit,
        inv: impl Fn(Role) -> Option<Role> + Copy,
        out: &mut S,
    ) -> Option<Made> {
        if out.stopped() {
            return None;
        }
        if let Some(m) = packed_xlit(l, inv) {
            return Some(m);
        }
        let canon = l.canon(inv);
        lit_admitted_loop(|_, budget| self.lit_try_insert_canon(canon, budget), out)
    }

    /// Bytes of `self` not accounted for in `Run::memory`, for [`super::dl_rules::DlRun::bytes`].
    pub(super) fn unadmitted_bytes(&self) -> usize {
        self.unadmitted_bytes.load(Ordering::Relaxed)
    }

    /// A copy of the interner with every literal at its id, for the closure check of
    /// item 1229's lemma, whose replay must not intern into the run it reads.
    #[cfg(test)]
    pub(super) fn snapshot(&self) -> Lits {
        let copy = Lits::default();
        let n = self.next.load(Ordering::Relaxed);
        {
            let mut ids = copy.ids.lock();
            for id in 0..n {
                let l = *self
                    .recs
                    .slot_with_delta(id)
                    .0
                    .get()
                    .expect("an interned literal");
                let _ = copy.recs.slot_with_delta(id).0.set(l);
                ids.insert(l, id);
            }
        }
        copy.next.store(n, Ordering::Relaxed);
        copy
    }

    /// Re-bases `unadmitted_bytes` to total `bytes` when starting a new saturation round that
    /// carries `self` forward from a previous run.
    pub(super) fn sync_unadmitted_on_begin_run(&mut self) {
        *self.unadmitted_bytes.get_mut() = *self.bytes.get_mut();
    }

    /// Whether a head holds an equality and the inequality of the same terms, in any
    /// encoding, which makes its clause a tautology.
    pub fn complementary(&self, head: &[Lit], inv: impl Fn(Role) -> Option<Role> + Copy) -> bool {
        head.iter().any(|&l| {
            matches!(l.kind(), EQ | XL)
                && matches!(self.view(l, inv), XLit::Eq(s, t)
                if head.iter().any(|&m| {
                    matches!(m.kind(), NE | XL) && self.view(m, inv) == XLit::Ne(s, t)
                }))
        })
    }

    /// [`Lits::complementary`], telling `read` of each literal of `head` that it tests,
    /// those of the inner search for an equality's inequality included, `None` once read
    /// answers false.
    pub(super) fn complementary_with(
        &self,
        head: &[Lit],
        inv: impl Fn(Role) -> Option<Role> + Copy,
        read: &mut dyn FnMut(usize) -> bool,
    ) -> Option<bool> {
        for &l in head {
            if !read(1) {
                return None;
            }
            #[cfg(test)]
            super::dl_rules::meter_probe::visit(1);
            if !matches!(l.kind(), EQ | XL) {
                continue;
            }
            let XLit::Eq(s, t) = self.view(l, inv) else {
                continue;
            };
            for &m in head {
                if !read(1) {
                    return None;
                }
                #[cfg(test)]
                super::dl_rules::meter_probe::visit(1);
                if matches!(m.kind(), NE | XL) && self.view(m, inv) == XLit::Ne(s, t) {
                    return Some(true);
                }
            }
        }
        Some(false)
    }

    /// The general form of any literal, canonical as [`XLit::canon`] makes it.
    pub fn view(&self, l: Lit, inv: impl Fn(Role) -> Option<Role>) -> XLit {
        use RTerm::Fx;
        let fun = |t: Term| match t {
            Term::Y => RTerm::Y,
            Term::X => RTerm::X,
            Term::Fun(g) => Fx(g),
        };
        match l.kind() {
            Y => XLit::Atom(l.atom(), RTerm::Y),
            RY => XLit::Role(l.atom(), RTerm::Y, RTerm::X).canon(inv),
            X => XLit::Atom(l.atom(), RTerm::X),
            F => XLit::Atom(l.atom(), Fx(l.fun())),
            RL => XLit::Role(l.atom(), RTerm::X, Fx(l.fun())).canon(inv),
            EQ => XLit::Eq(Fx(l.fun()), fun(l.term())).canon(inv),
            NE => XLit::Ne(Fx(l.fun()), fun(l.term())).canon(inv),
            _ => *self
                .recs
                .slot(l.xid(), &self.bytes)
                .get()
                .expect("a literal the run interned"),
        }
    }

    /// The literals interned.
    pub fn len(&self) -> usize {
        self.next.load(Ordering::Relaxed) as usize
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// The bytes of the map and of the segments.
    pub fn bytes(&self) -> usize {
        self.bytes.load(Ordering::Relaxed)
    }
}

/// The packed form of an equality or inequality of two terms when both are y or successor
/// terms over x and they differ.
fn packed_pair(kind: u64, a: RTerm, b: RTerm) -> Option<Lit> {
    let t = |r: RTerm| match r {
        RTerm::Y => Some(Term::Y),
        RTerm::Fx(g) => Some(Term::Fun(g)),
        _ => None,
    };
    let (a, b) = (t(a)?, t(b)?);
    match Lit::pair(kind, a, b) {
        Made::Lit(l) => Some(l),
        _ => None,
    }
}

/// The key of the total order on atoms over x. Fresh classes come first, then named
/// classes, then other expressions, ordered by ID within each group.
#[inline]
pub fn rank(ix: &Index, a: Ex) -> (u8, Ex) {
    let r = match ix.head(a).node {
        // the name of a minimum ranks with the conjunction of its witnesses
        Node::Fresh(_) if ix.dl.as_deref().is_some_and(|d| d.is_least(a)) => 3,
        Node::Fresh(_) => 1,
        Node::Class(_) => 2,
        _ => 3,
    };
    (r, a)
}

/// A context clause: its body, then its head, each sorted.
#[derive(Clone, PartialEq, Eq, Hash, Debug)]
pub enum Clause {
    // These literals live in the Store's contiguous Stored slab or the
    // message table's stable segment. No separate allocation or offset
    // is needed for a unit or binary clause.
    Inline { lits: [Lit; 2], len: u8, body: u8 },
    Wide { lits: Box<[Lit]>, body: u32 },
}

impl Clause {
    /// A clause from a body and a head, each sorted and without repeats here.
    pub fn new(mut body: Vec<Lit>, mut head: Vec<Lit>) -> Clause {
        body.sort_unstable();
        body.dedup();
        head.sort_unstable();
        head.dedup();
        Clause::from_sorted(body, head)
    }

    /// Builds a clause from already-sorted, deduplicated `body` and `head`. Reuses `head`
    /// without a copy when `body` is empty (and `body` when `head` is empty), and uses an
    /// exact-capacity combined buffer otherwise.
    pub(super) fn from_sorted(mut body: Vec<Lit>, head: Vec<Lit>) -> Clause {
        if body.len() + head.len() <= 2 {
            let mut lits = [Lit(0); 2];
            let len = body.len() + head.len();
            lits[..body.len()].copy_from_slice(&body);
            lits[body.len()..len].copy_from_slice(&head);
            return Clause::Inline {
                lits,
                len: len as u8,
                body: body.len() as u8,
            };
        }
        if body.is_empty() {
            return Clause::Wide {
                lits: head.into_boxed_slice(),
                body: 0,
            };
        }
        let b = body.len() as u32;
        if head.is_empty() {
            return Clause::Wide {
                lits: body.into_boxed_slice(),
                body: b,
            };
        }
        let total = body.len() + head.len();
        if body.capacity() == total {
            body.extend(head);
            return Clause::Wide {
                lits: body.into_boxed_slice(),
                body: b,
            };
        }
        let mut lits = Vec::with_capacity(total);
        lits.extend_from_slice(&body);
        lits.extend_from_slice(&head);
        drop(body);
        drop(head);
        Clause::Wide {
            lits: lits.into_boxed_slice(),
            body: b,
        }
    }

    /// Upper bound on temporary copy/shrink allocation in [`Clause::from_sorted`].
    fn build_alloc_bound(body: &Vec<Lit>, head: &Vec<Lit>) -> Option<usize> {
        let total = body.len().checked_add(head.len())?;
        if total <= 2 {
            return Some(0);
        }
        let bytes = total.checked_mul(std::mem::size_of::<Lit>())?;
        if body.is_empty() {
            Some(if head.len() == head.capacity() {
                0
            } else {
                bytes
            })
        } else if head.is_empty() {
            Some(if body.len() == body.capacity() {
                0
            } else {
                bytes
            })
        } else if body.capacity() == total {
            Some(0)
        } else {
            Some(bytes)
        }
    }
    #[inline]
    fn parts(&self) -> (&[Lit], usize) {
        match self {
            Self::Inline { lits, len, body } => (&lits[..*len as usize], *body as usize),
            Self::Wide { lits, body } => (lits, *body as usize),
        }
    }

    #[inline]
    pub fn body(&self) -> &[Lit] {
        let (lits, n) = self.parts();
        &lits[..n]
    }
    #[inline]
    pub fn head(&self) -> &[Lit] {
        let (lits, n) = self.parts();
        &lits[n..]
    }
    fn literal_heap(&self) -> usize {
        match self {
            Self::Inline { .. } => 0,
            Self::Wide { lits, .. } => size_of_val(lits.as_ref()),
        }
    }
    pub fn bytes(&self) -> usize {
        std::mem::size_of::<Clause>() + self.literal_heap()
    }
    /// A signature of the literals: one bit for each, by a hash, so that a clause whose
    /// signature has a bit that another's lacks does not subsume it.
    #[cfg(test)]
    pub fn sig(&self) -> u64 {
        self.parts().0.iter().fold(0, |s, l| s | l.sig_bit())
    }
    /// Whether this clause subsumes `other`: its body and its head are subsets of
    /// `other`'s.
    #[cfg(test)]
    pub fn subsumes(&self, other: &Clause) -> bool {
        subset(self.body(), other.body()) && subset(self.head(), other.head())
    }
    /// The maximal literals of the head under the order of a rooted run: each literal that
    /// no other literal of the head is above, without the atoms over y alone, in the head's
    /// order. An atom over y alone is never selected itself and only goes by Pred, so it
    /// does not hide a non-`pred_ready` inequality (`x ≉ y`). Empty when no literal of the
    /// head but those atoms is maximal.
    pub fn maximal_rooted(&self, o: &Rooted, out: &mut Vec<Lit>) {
        out.clear();
        let head = self.head();
        let dominates =
            |w: XLit, v: XLit| !(Rooted::over_y(w) && matches!(v, XLit::Ne(..))) && o.gt(w, v);
        match head {
            [] => return,
            &[only] => {
                if !Rooted::over_y(o.view(only)) {
                    out.push(only);
                }
                return;
            }
            &[first, second] => {
                let a = o.view(first);
                let b = o.view(second);
                if !Rooted::over_y(a) && !dominates(b, a) {
                    out.push(first);
                }
                if !Rooted::over_y(b) && !dominates(a, b) {
                    out.push(second);
                }
                return;
            }
            _ => {}
        }
        let views: Vec<XLit> = head.iter().map(|&l| o.view(l)).collect();
        if o.atom_maxima(head, &views, out) {
            return;
        }
        for (i, &v) in views.iter().enumerate() {
            if Rooted::over_y(v) {
                continue;
            }
            if !views.iter().any(|&w| dominates(w, v)) {
                out.push(head[i]);
            }
        }
    }

    /// Whether a clause of a run without the root whose head has no maximal literal may go
    /// to a predecessor: each general literal of its head is `x ≈ y`, which Pred sends as
    /// `f(x) ≈ x`. A head with `x ≉ y` stays in its context, since that literal is no
    /// trigger of Pred and leaving it out would strengthen the clause (item 1450).
    pub fn unrooted_pred_ready(&self, lits: &Lits) -> bool {
        self.head().iter().all(|&l| {
            l.kind() != XL
                || matches!(
                    lits.view(l, |_| None),
                    XLit::Eq(RTerm::X, RTerm::Y) | XLit::Eq(RTerm::Y, RTerm::X)
                )
        })
    }

    /// The maximal literals of the head under the context order: the one literal over a
    /// successor term that is greatest, else the greatest atom over x. Empty when the head
    /// is over y alone.
    pub fn maximal(&self, ix: &Index, out: &mut Vec<Lit>) {
        out.clear();
        let head = self.head();
        if let Some(&m) = head
            .iter()
            .filter(|l| matches!(l.kind(), F | RL | EQ | NE))
            .max_by_key(|l| l.succ_key())
        {
            out.push(m);
            return;
        }
        if let Some(&m) = head
            .iter()
            .filter(|l| l.kind() == X)
            .max_by_key(|l| rank(ix, l.atom()))
        {
            out.push(m);
        }
    }
}

/// The context order of a rooted run, admissible in the sense of Definition 7 of Tena Cucala,
/// Cuenca Grau and Horrocks (*Pay-As-You-Go Consequence-Based Reasoning for the Description
/// Logic SROIQ*, Artificial Intelligence 2021), with the a-admissible order on function
/// symbols and constants that puts every function symbol above every constant and orders
/// each kind by id. Every context of the run uses it, the root's included, apart from how
/// the named classes over x compare, which [`Rooted::total_named`] sets per context.
///
/// On a-terms it is the lexicographic path order with `f(x) ≻ g(x)` for f above g, `f(x)`
/// above x, y and every constant, `x ≻ y`, constants by id, and `f(u) ≻ g(v)` when f is above
/// g or f is g and u is above v. x and y are incomparable with every constant (Definition 7,
/// condition 3). An atom is above x, y and every term no greater than one of its own terms,
/// and a successor `f(x)` is above atoms with only variable arguments. A literal is the
/// multiset of its terms, `{A, true}` for an atom, `{s, t}` for `s ≈ t` and `{s, s, t, t}`
/// for `s ≉ t`, and literals are compared by the multiset extension.
///
/// Atoms fall into four groups. An atom over a successor term, `f(x)` or `f(u)`, is above
/// every atom without one, and such atoms are ordered as the runs without constants order
/// them: by the greatest function symbol, then its constant, the role atom above the atom
/// over the term, and then by predicate and terms. Of the other atoms, an atom over a
/// constant is above only the atoms that replacing its terms by smaller ones gives, which
/// condition 5 asks of a function-free atom that mentions a constant. The atoms over x
/// alone, `B(x)` and the loops `S(x, x)`, are above every atom that mentions y without a
/// constant or a successor term. Among them the named classes are above no other atom over
/// x, and the others are above every named class and ordered by [`rank`], the loops last.
/// In a query context the named classes are mutually incomparable, and elsewhere they are
/// ordered by id. The atoms that mention y alone are above only what condition 5 allows. So
/// in a query context a named class over x is above only x, true and literals that mention
/// y, which is condition C2 of the journal's Theorem 2 for every query of a named class, and
/// a context's units of named classes are complete without the candidate tests.
pub struct Rooted<'a> {
    pub ix: &'a Index,
    pub lits: &'a Lits,
    /// a role's inverse, the qualified roles' included
    pub inv: &'a (dyn Fn(Role) -> Option<Role> + Sync),
    /// whether two ground literals compare by the one order every context shares (F24,
    /// item 804's second departure), which puts a role atom above a class atom, a
    /// predicate above every equality and inequality of constants, and otherwise compares
    /// by the predicate's id and then the constants from the left
    pub ground_total: bool,
    /// whether the context is no query context, so that its order ranks the named classes
    /// over x by id, below every other atom over x, instead of leaving them incomparable
    /// (F24, item 1705). Condition C2 of the journal's Theorem 2 constrains only the order
    /// of a query context, and its Definition 3 gives each context an order of its own.
    pub total_named: bool,
}

#[cfg(test)]
thread_local! {
    static GROUND_TOTAL_TEST: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

/// Temporarily overrides [`ground_total`] on the current thread for deterministic tests.
#[cfg(test)]
#[allow(dead_code)]
pub(crate) fn with_ground_total<R>(on: bool, f: impl FnOnce() -> R) -> R {
    struct Reset(Option<bool>);
    impl Drop for Reset {
        fn drop(&mut self) {
            GROUND_TOTAL_TEST.with(|c| c.set(self.0));
        }
    }
    let prev = GROUND_TOTAL_TEST.with(|c| c.replace(Some(on)));
    let _reset = Reset(prev);
    f()
}

/// Whether every context compares two ground literals by one shared order, item 804's
/// second departure.
pub fn ground_total() -> bool {
    #[cfg(test)]
    if let Some(v) = GROUND_TOTAL_TEST.with(|c| c.get()) {
        return v;
    }
    true
}

/// A term of the rooted order: true, an a-term or an atom.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum OTerm {
    True,
    A(RTerm),
    P(XLit),
}

/// The groups of the rooted order's atoms, as [`Rooted`] describes them.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Group {
    Succ,
    Const,
    X,
    Y,
}

impl Rooted<'_> {
    /// The general form of a literal.
    #[inline]
    pub fn view(&self, l: Lit) -> XLit {
        self.lits.view(l, self.inv)
    }

    /// A retained inequality to a smaller constant from factoring on `s ≈ b`.
    pub(super) fn factor_residue(&self, head: &[Lit], b: u32) -> Option<Lit> {
        head.iter()
            .copied()
            .find(|&l| matches!(self.view(l), XLit::Ne(RTerm::C(_), RTerm::C(high)) if high == b))
    }

    /// `s ≻ t` on a-terms.
    pub fn a_gt(s: RTerm, t: RTerm) -> bool {
        use RTerm::*;
        match (s, t) {
            (Fx(f), Fx(g)) => f > g,
            (Fx(_), X | Y | C(_)) => true,
            (X, Y) => true,
            (C(u), C(v)) => u > v,
            (Fc(f, u), Fc(g, v)) => f > g || f == g && u > v,
            (Fc(..), C(_)) => true,
            _ => false,
        }
    }

    fn a_ge(s: RTerm, t: RTerm) -> bool {
        s == t || Rooted::a_gt(s, t)
    }

    /// The terms of an atom.
    fn args(p: XLit) -> ([RTerm; 2], usize) {
        match p {
            XLit::Atom(_, a) => ([a, a], 1),
            XLit::Role(_, a, b) => ([a, b], 2),
            _ => unreachable!("an atom"),
        }
    }

    fn group(p: XLit) -> Group {
        let (ts, n) = Rooted::args(p);
        let ts = &ts[..n];
        if ts.iter().any(|t| matches!(t, RTerm::Fx(_) | RTerm::Fc(..))) {
            Group::Succ
        } else if ts.iter().any(|t| matches!(t, RTerm::C(_))) {
            Group::Const
        } else if ts.iter().all(|&t| t == RTerm::X) {
            Group::X
        } else {
            Group::Y
        }
    }

    /// The key of the total order on the atoms over a successor term: the greatest
    /// successor term, the role atom above the atom, the predicate, then the terms.
    fn succ_key(p: XLit) -> (Ex, u32, u8, u32, [u64; 2]) {
        let code = |t: RTerm| -> u64 {
            match t {
                RTerm::Y => 0,
                RTerm::X => 1,
                RTerm::C(u) => 2 + u as u64,
                RTerm::Fx(f) => (1 << 33) + f as u64,
                RTerm::Fc(f, u) => (1 << 34) + ((f as u64) << 32 | u as u64),
            }
        };
        let (ts, n) = Rooted::args(p);
        let mut top = (0, 0);
        for &t in &ts[..n] {
            let k = match t {
                RTerm::Fx(f) => (f, 0),
                RTerm::Fc(f, u) => (f, u),
                _ => continue,
            };
            top = top.max(k);
        }
        match p {
            XLit::Atom(b, a) => (top.0, top.1, 0, b, [code(a), 0]),
            XLit::Role(s, a, b) => (top.0, top.1, 1, s, [code(a), code(b)]),
            _ => unreachable!("an atom"),
        }
    }

    /// Whether atom q is atom p with its terms replaced by smaller ones (Definition 7,
    /// condition 5, and the monotonicity of the order).
    fn smaller_terms(&self, p: XLit, q: XLit) -> bool {
        let pointwise =
            |a: &[RTerm], b: &[RTerm]| a.iter().zip(b).all(|(&s, &t)| Rooted::a_ge(s, t)) && a != b;
        match (p, q) {
            (XLit::Atom(b, s), XLit::Atom(c, t)) => b == c && pointwise(&[s], &[t]),
            (XLit::Role(r, a, b), XLit::Role(s, c, d)) => {
                (r == s && pointwise(&[a, b], &[c, d]))
                    || ((self.inv)(s) == Some(r) && pointwise(&[a, b], &[d, c]))
            }
            _ => false,
        }
    }

    /// `p ≻ q` on atoms.
    fn p_gt(&self, p: XLit, q: XLit) -> bool {
        use Group::*;
        let (gp, gq) = (Rooted::group(p), Rooted::group(q));
        match (gp, gq) {
            (Succ, Succ) => Rooted::succ_key(p) > Rooted::succ_key(q),
            (Succ, _) => true,
            (X, Y) => true,
            (X, X) => self.x_key(p) > self.x_key(q),
            (Const, Const) | (Y, Y) => self.smaller_terms(p, q),
            _ => false,
        }
    }

    /// The key of the order on the atoms over x alone: none for a named class in a query
    /// context, which is above no other, and the class's id below every other key in a
    /// context that is no query context, else above every named class by [`rank`], the
    /// loops last.
    fn x_key(&self, p: XLit) -> Option<(u8, Ex)> {
        match p {
            XLit::Atom(b, _) => {
                // a rooted run ranks no atom lowest, so the ranks are 1, 2 and 3
                let (r, b) = rank(self.ix, b);
                if r == 2 {
                    self.total_named.then_some((0, b))
                } else {
                    Some((r, b))
                }
            }
            XLit::Role(s, ..) => Some((4, s)),
            _ => None,
        }
    }

    /// `s ≻ t` on the terms of the rooted order.
    fn t_gt(&self, s: OTerm, t: OTerm) -> bool {
        match (s, t) {
            (OTerm::True, _) => false,
            (_, OTerm::True) => true,
            (OTerm::A(a), OTerm::A(b)) => Rooted::a_gt(a, b),
            (OTerm::A(RTerm::Fx(_)), OTerm::P(p)) => {
                matches!(Rooted::group(p), Group::X | Group::Y)
            }
            (OTerm::A(_), OTerm::P(_)) => false,
            (OTerm::P(p), OTerm::A(t)) => {
                let (ts, n) = Rooted::args(p);
                matches!(t, RTerm::X | RTerm::Y)
                    || ts[..n].iter().any(|&a| Rooted::a_ge(a, t))
                    // with the shared order a predicate is above every constant
                    || self.ground_total && matches!(t, RTerm::C(_)) && Rooted::plain_ground(p)
            }
            (OTerm::P(p), OTerm::P(q)) => p != q && self.p_gt(p, q),
        }
    }

    /// A literal as the multiset of its terms.
    fn terms(l: XLit) -> ([OTerm; 4], usize) {
        match l {
            XLit::Atom(..) | XLit::Role(..) => {
                ([OTerm::P(l), OTerm::True, OTerm::True, OTerm::True], 2)
            }
            XLit::Eq(a, b) => ([OTerm::A(a), OTerm::A(b), OTerm::True, OTerm::True], 2),
            XLit::Ne(a, b) => ([OTerm::A(a), OTerm::A(a), OTerm::A(b), OTerm::A(b)], 4),
        }
    }

    /// Whether a literal is ground and function-free: `B(u)`, `S(u, v)`, `u ≈ v` or
    /// `u ≉ v`.
    fn plain_ground(l: XLit) -> bool {
        let (ts, n) = terms_of(l);
        ts[..n].iter().all(|t| matches!(t, RTerm::C(_)))
    }

    /// The key of the shared order on ground atoms: a role atom above a class atom, then
    /// the predicate's id, then the constants from the left, on the canonical reading of
    /// a role atom.
    fn ground_key(&self, p: XLit) -> (u8, u32, u32, u32) {
        match p.canon(self.inv) {
            XLit::Atom(b, RTerm::C(u)) => (0, b, u, 0),
            XLit::Role(s, RTerm::C(a), RTerm::C(b)) => (1, s, a, b),
            _ => unreachable!("a ground atom"),
        }
    }

    /// Selects maxima when the atom order on this head reduces to comparing keys.
    /// Atom literals share the truth term, so their comparison is the predicate order.
    fn atom_maxima(&self, head: &[Lit], views: &[XLit], out: &mut Vec<Lit>) -> bool {
        let mut has_succ = false;
        let mut all_x = true;
        let mut all_ground = self.ground_total;
        for &p in views {
            if matches!(p, XLit::Eq(..) | XLit::Ne(..)) {
                return false;
            }
            if !has_succ {
                let group = Self::group(p);
                has_succ = group == Group::Succ;
                all_x &= group == Group::X;
                all_ground = all_ground && group == Group::Const && Self::plain_ground(p);
            }
        }

        let atoms = head.iter().copied().zip(views.iter().copied());
        if has_succ {
            // The ground override cannot compare a successor atom to any other atom.
            // The predicate order puts every successor atom above every other group.
            maxima_by_key(
                atoms
                    .filter(|&(_, p)| Self::group(p) == Group::Succ)
                    .map(|(l, p)| (l, Self::succ_key(p))),
                out,
            );
        } else if all_x {
            // The None key ties all named classes.
            maxima_by_key(atoms.map(|(l, p)| (l, self.x_key(p))), out);
        } else if all_ground {
            maxima_by_key(atoms.map(|(l, p)| (l, self.ground_key(p))), out);
        } else {
            return false;
        }
        true
    }

    /// `a ≻ b` on literals: the multiset extension of the order on terms, and with
    /// `ground_total` the shared order on two ground literals.
    pub fn gt(&self, a: XLit, b: XLit) -> bool {
        if a == b {
            return false;
        }
        if self.ground_total && Rooted::plain_ground(a) && Rooted::plain_ground(b) {
            let atom = |l: XLit| matches!(l, XLit::Atom(..) | XLit::Role(..));
            match (atom(a), atom(b)) {
                (true, true) => return self.ground_key(a) > self.ground_key(b),
                (true, false) => return true,
                (false, true) => return false,
                (false, false) => {}
            }
        }
        let (mut ra, mut ra_len) = Rooted::terms(a);
        let (mb, nb) = Rooted::terms(b);
        // the multiset differences, kept on the stack so `maximal_rooted` never allocates
        // inside comparisons while its views buffer is live
        let mut rb = [OTerm::True; 4];
        let mut rb_len = 0usize;
        for &t in &mb[..nb] {
            if let Some(k) = ra[..ra_len].iter().position(|&s| s == t) {
                ra_len -= 1;
                ra[k] = ra[ra_len];
            } else {
                rb[rb_len] = t;
                rb_len += 1;
            }
        }
        ra_len > 0
            && rb[..rb_len]
                .iter()
                .all(|&t| ra[..ra_len].iter().any(|&s| self.t_gt(s, t)))
    }

    /// Whether a literal is an atom over y alone, which only Pred reads: no rule selects
    /// it, and Eq never rewrites its y. An equality or inequality of x and y can be
    /// selected, since Eq rewrites its x.
    pub fn over_y(l: XLit) -> bool {
        matches!(l, XLit::Atom(..) | XLit::Role(..)) && Rooted::group(l) == Group::Y
    }
}

/// Finds the greatest key before writing any ties so the output only grows for maxima.
fn maxima_by_key<K: Ord>(atoms: impl Iterator<Item = (Lit, K)> + Clone, out: &mut Vec<Lit>) {
    if let Some(best) = atoms.clone().map(|(_, key)| key).max() {
        for (lit, key) in atoms {
            if key == best {
                out.push(lit);
            }
        }
    }
}

/// [`subset`] of two sorted slices, telling `read` of each literal of `b`
/// that it steps over, `None` once read answers false.
#[inline]
pub(super) fn subset_with<F: FnMut(usize) -> bool + ?Sized>(
    a: &[Lit],
    b: &[Lit],
    read: &mut F,
) -> Option<bool> {
    if a.len() > b.len() {
        return Some(false);
    }
    let mut j = 0;
    for &x in a {
        loop {
            if !read(1) {
                return None;
            }
            if j < b.len() && b[j] < x {
                j += 1;
                continue;
            }
            break;
        }
        if j == b.len() || b[j] != x {
            return Some(false);
        }
        j += 1;
    }
    Some(true)
}

/// Whether sorted `a` is a subset of sorted `b`.
/// Whether the sorted literals `a` without repeats are among the sorted literals `b`
/// without repeats.
pub(super) fn subset(a: &[Lit], b: &[Lit]) -> bool {
    if a.len() > b.len() {
        return false;
    }
    let mut j = 0;
    for &x in a {
        while j < b.len() && b[j] < x {
            j += 1;
        }
        if j == b.len() || b[j] != x {
            return false;
        }
        j += 1;
    }
    true
}

/// One segment of a [`Segs`], made on first use.
type Segment<T> = OnceLock<Box<[OnceLock<T>]>>;

/// An append-only list whose entries never move, in segments that double, so that a worker
/// reads an entry without a lock.
struct Segs<T> {
    segs: Box<[Segment<T>]>,
}

/// The entries of the first segment of [`Segs`]; each further one doubles.
const SEG0: usize = 1024;

impl<T> Default for Segs<T> {
    fn default() -> Segs<T> {
        Segs {
            segs: (0..32).map(|_| OnceLock::new()).collect(),
        }
    }
}

impl<T> Segs<T> {
    /// Bytes of the segment that `id` would allocate if not yet initialized.
    fn next_seg_bytes(&self, id: u32) -> usize {
        let off = id as usize;
        let k = (off / SEG0 + 1).ilog2() as usize;
        if self.segs[k].get().is_some() {
            0
        } else {
            (SEG0 << k) * std::mem::size_of::<OnceLock<T>>()
        }
    }

    /// The slot of entry `id`, initializing its segment on first use and returning the
    /// newly allocated segment bytes (`0` when already initialized).
    fn slot_with_delta(&self, id: u32) -> (&OnceLock<T>, usize) {
        let off = id as usize;
        let k = (off / SEG0 + 1).ilog2() as usize;
        let at = off - SEG0 * ((1 << k) - 1);
        let mut grown = 0usize;
        let seg = self.segs[k].get_or_init(|| {
            grown = (SEG0 << k) * std::mem::size_of::<OnceLock<T>>();
            (0..SEG0 << k).map(|_| OnceLock::new()).collect()
        });
        (&seg[at], grown)
    }

    /// The slot of entry `id`, whose segment is made on first use and its bytes added to
    /// `bytes`.
    fn slot(&self, id: u32, bytes: &AtomicUsize) -> &OnceLock<T> {
        let (slot, grown) = self.slot_with_delta(id);
        if grown > 0 {
            bytes.fetch_add(grown, Ordering::Relaxed);
        }
        slot
    }
}

/// The clauses that contexts send one another, by id: an append-only table whose entries
/// never move, so that a worker reads one without a lock.
#[derive(Default)]
pub struct Table {
    next: AtomicU32,
    segs: Segs<Clause>,
    bytes: AtomicUsize,
    unadmitted_bytes: AtomicUsize,
    append_lock: parking_lot::Mutex<()>,
}

impl Table {
    fn slot(&self, id: u32) -> &OnceLock<Clause> {
        self.segs.slot(id, &self.bytes)
    }

    #[cfg(test)]
    pub fn push(&self, c: Clause) -> u32 {
        let _w = self.append_lock.lock();
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        let (slot, grown) = self.segs.slot_with_delta(id);
        let used = c.bytes() + grown;
        self.bytes.fetch_add(used, Ordering::Relaxed);
        self.unadmitted_bytes.fetch_add(used, Ordering::Relaxed);
        let _ = slot.set(c);
        id
    }

    pub fn get(&self, id: u32) -> &Clause {
        self.slot(id).get().expect("a clause the table holds")
    }

    pub fn bytes(&self) -> usize {
        self.bytes.load(Ordering::Relaxed)
    }

    pub(super) fn unadmitted_bytes(&self) -> usize {
        self.unadmitted_bytes.load(Ordering::Relaxed)
    }

    pub(super) fn sync_unadmitted_on_begin_run(&mut self) {
        *self.unadmitted_bytes.get_mut() = *self.bytes.get_mut();
    }

    /// The clauses the table holds.
    pub fn len(&self) -> usize {
        self.next.load(Ordering::Relaxed) as usize
    }

    /// A copy of the table with every clause at its id, for the closure check of item
    /// 1229's lemma, whose replay must not append to the run it reads.
    #[cfg(test)]
    pub(super) fn snapshot(&self) -> Table {
        let copy = Table::default();
        for id in 0..self.len() as u32 {
            let at = copy.push(self.get(id).clone());
            debug_assert_eq!(at, id);
        }
        copy
    }
}

/// Unwind-safe credit holder for slot-bound [`Table`] appends, refunding any unused
/// reservation strictly outside [`Table::append_lock`].
struct TableAdmittedCredit<'a, S: Sink> {
    out: &'a mut S,
    held: usize,
}

impl<S: Sink> Drop for TableAdmittedCredit<'_, S> {
    fn drop(&mut self) {
        if self.held > 0 {
            let back = std::mem::take(&mut self.held);
            self.out.credit_dl(back);
        }
    }
}

/// Appends a clause to `out.dl().table` with slot-bound pre-admission and deferred
/// construction: `make` is invoked only after credit covering `clause_bytes` and any new
/// segment for the exact next ID is confirmed under `Table::append_lock`.
///
/// Admitted bytes live in `Run::memory` (not `Table::unadmitted_bytes`) so they are never
/// double-counted, and any panic or refusal during top-up admission cleanly refunds all
/// prior grants strictly outside `Table::append_lock`.
pub(super) fn push_clause_admitted<S: Sink>(
    out: &mut S,
    clause_bytes: usize,
    make: impl FnOnce() -> Clause,
) -> Option<u32> {
    let mut credit = TableAdmittedCredit { out, held: 0 };
    let mut make = Some(make);
    loop {
        if credit.out.stopped() {
            return None;
        }
        enum Step {
            Done(u32),
            Need(usize),
            Overflow,
        }
        let step = {
            let table = &credit.out.dl().table;
            let _w = table.append_lock.lock();
            let id = table.next.load(Ordering::Relaxed);
            let seg_bytes = table.segs.next_seg_bytes(id);
            match clause_bytes.checked_add(seg_bytes) {
                None => Step::Overflow,
                Some(total) if total <= credit.held => {
                    let c = make.take().expect("clause constructor")();
                    let actual_id = table.next.fetch_add(1, Ordering::Relaxed);
                    debug_assert_eq!(actual_id, id);
                    let (slot, grown) = table.segs.slot_with_delta(actual_id);
                    debug_assert_eq!(grown, seg_bytes);
                    let actual_used = c.bytes() + grown;
                    debug_assert!(
                        actual_used <= credit.held,
                        "clause_bytes bound {clause_bytes} < actual {}",
                        c.bytes()
                    );
                    table.bytes.fetch_add(actual_used, Ordering::Relaxed);
                    let _ = slot.set(c);
                    credit.held -= actual_used;
                    Step::Done(actual_id)
                }
                Some(total) => Step::Need(total - credit.held),
            }
        };
        match step {
            Step::Done(id) => return Some(id),
            Step::Overflow => {
                if credit.held > 0 {
                    let back = std::mem::take(&mut credit.held);
                    credit.out.credit_dl(back);
                }
                credit.out.speculative_overflow();
                return None;
            }
            Step::Need(needed) => {
                if !credit.out.admit_dl(needed) {
                    return None;
                }
                credit.held += needed;
            }
        }
    }
}

const _: () = assert!(std::mem::size_of::<Stored>() <= 64);

/// An entry of a bucket that the search for a clause that subsumes a new one reads
/// ([`Store::by_last`] and [`Store::empty`]): the clause's id with a copy of its signature
/// and a hint that it is dead (item 712). The search skips an entry whose signature has a
/// bit that the new clause's lacks, or whose hint says dead, without reading the clause.
/// The hint is set only on a clause that is dead, and the search still reads
/// [`Store::is_dead`] when the hint says live, so a hint that was not set costs a read and
/// never changes an answer.
#[derive(Clone, Copy, Debug)]
pub(super) struct Cand {
    sig: u64,
    id: u32,
    dead: bool,
    /// `c.body().len().min(u8::MAX)` — sound lower bound for fast subsumption rejection
    body_len: u8,
    /// `c.head().len().min(u8::MAX)` — sound lower bound for fast subsumption rejection
    head_len: u8,
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<Cand>() == 16);

impl Cand {
    fn new(c: &Clause, sig: u64, id: u32) -> Self {
        Self {
            sig,
            id,
            dead: false,
            body_len: c.body().len().min(255) as u8,
            head_len: c.head().len().min(255) as u8,
        }
    }

    /// Whether the entry's clause may subsume a clause whose signature is `sig`.
    #[inline]
    #[cfg(test)]
    fn may_subsume(self, sig: u64) -> bool {
        !self.dead && self.sig & !sig == 0
    }

    /// Whether the entry's clause may subsume a clause whose signature is `sig`, body length
    /// is `body_len`, and whose matching head prefix has length `max_head_len`.
    #[inline]
    fn may_subsume_len(self, sig: u64, body_len: usize, max_head_len: usize) -> bool {
        !self.dead
            && (self.sig & !sig) == 0
            && (self.body_len as usize) <= body_len
            && (self.head_len as usize) <= max_head_len
    }
}

/// Sets the dead hint of clause `id`, whose body is `body` and head is `head`, in the
/// bucket that holds it. A bucket holds its ids in increasing order, since each insertion
/// appends the next id.
fn hint_dead(
    by_last: &mut FxHashMap<Lit, Vec<Cand>>,
    by_anchor: &mut FxHashMap<Lit, Vec<Cand>>,
    empty: &mut [Cand],
    body: &[Lit],
    head: &[Lit],
    id: u32,
) {
    match head.last() {
        Some(l) => {
            if let Some(b) = by_last.get_mut(l)
                && let Ok(k) = b.binary_search_by_key(&id, |e| e.id)
            {
                b[k].dead = true;
            }
        }
        None => {
            if let Ok(k) = empty.binary_search_by_key(&id, |e| e.id) {
                empty[k].dead = true;
                return;
            }
            if !by_anchor.is_empty() {
                for l in body {
                    if let Some(b) = by_anchor.get_mut(l)
                        && let Ok(k) = b.binary_search_by_key(&id, |e| e.id)
                    {
                        b[k].dead = true;
                        return;
                    }
                }
            }
        }
    }
}

/// A clause of a context's store.
#[derive(Clone)]
pub struct Stored {
    pub c: Clause,
    /// [`Clause::sig`]
    sig: u64,
    /// A direct retirement by a short batch or a head kill. Store::is_dead also
    /// checks the bitmap published by large backward retirements.
    dead: bool,
    /// the rules have run on it
    pub done: bool,
    /// its id in the run's table, once sent to a predecessor, which is the root's id of
    /// the same unit once the root delivered it in a run that forwards root units
    pub sent: Option<u32>,
    /// its maximal literal once processed, when it has one
    pub max: Option<Lit>,
    /// The whole head is maximal and supplies its own posting.
    whole_head: bool,
    /// in a context other than the root of a rooted run, the processed clause has a
    /// ground literal in its body and is fully selected ([`super::dl_rules::selection_flags`]):
    /// controls non-local mixed Eq/Factor and (without [`super::dl_rules::sel_partners_x`])
    /// Hyper-over-x / Fc-Pred partner eligibility
    pub sel: bool,
    /// in a context other than the root of a rooted run, the processed clause has a
    /// ground or `f_e(u)` literal in its body and is cut from non-local ground Hyper,
    /// head-side Join, and purely ground/Fc Eq/Factor ([`super::dl_rules::ground_body_cut`]),
    /// even when [`super::dl_rules::select_ground`] is off (item 1250)
    pub gbody: bool,
    /// in a context other than the root of a rooted run, the clause is an exact empty-body
    /// unit delivered from the root in this run (`RPred`)
    pub fact: bool,
    /// in a context other than the root of a rooted run, the clause is an exact unmodified
    /// empty-body clause delivered from the root in this run (`RPred`), unit or multi-head,
    /// so the root already holds it or a stronger clause (item 1435)
    pub from_root: bool,
    /// the processed clause has a maximal equality between x and a successor term of a
    /// constant, so it counts in [`ByTerm::x_succ_eqs`] until it dies (item 1521)
    x_succ_eq: bool,
}

#[cfg(test)]
impl Stored {
    pub(super) fn set_dead_for_test(&mut self, dead: bool) {
        self.dead = dead;
    }
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<Stored>() == 64);

#[cfg(test)]
thread_local! {
    static ANCHOR_TEST: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

/// Runs `f` with [`anchor_contradictions`] set to `on` on the current thread, for tests
/// that compare the two arms in one binary.
#[cfg(test)]
pub(crate) fn with_anchor_contradictions<R>(on: bool, f: impl FnOnce() -> R) -> R {
    struct Reset(Option<bool>);
    impl Drop for Reset {
        fn drop(&mut self) {
            ANCHOR_TEST.with(|c| c.set(self.0));
        }
    }
    let prev = ANCHOR_TEST.with(|c| c.replace(Some(on)));
    let _reset = Reset(prev);
    f()
}

/// Whether a store keeps each clause with an empty head and a nonempty body under one
/// literal of its body, so that the search for a clause that subsumes a new one reads only
/// the buckets of the new clause's body literals (item 1525).
/// Tests can compare this with the flat contradiction list, which the search reads as
/// well as the buckets.
pub fn anchor_contradictions() -> bool {
    #[cfg(test)]
    if let Some(v) = ANCHOR_TEST.with(|c| c.get()) {
        return v;
    }
    true
}

/// The census of item 1525 for the tests: the stored clauses that the boolean search for
/// a subsuming clause reads, and the checks of its answer against
/// [`Store::subsumed_by_scan`] when a test turns the oracle on for its thread.
#[cfg(test)]
pub(crate) mod anchor_probe {
    use std::cell::Cell;

    /// What the searches and insertions of one observation did.
    #[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
    pub(crate) struct Census {
        /// the entries of the list and buckets of clauses with an empty head that the
        /// searches for a subsuming clause reached, whole buckets counted
        pub read: usize,
        /// the searches that a clause of a bucket of [`super::Store::by_anchor`] answered
        pub anchored_hits: usize,
        /// the answers that the oracle checked
        pub checked: usize,
        /// the clauses that the backward pass of insertions with an empty head read
        pub back: usize,
        /// the insertions with an empty head and a nonempty body
        pub conditional: usize,
        /// the insertions with an empty head and an empty body
        pub genuine: usize,
    }

    thread_local! {
        static CENSUS: Cell<Census> = const {
            Cell::new(Census {
                read: 0,
                anchored_hits: 0,
                checked: 0,
                back: 0,
                conditional: 0,
                genuine: 0,
            })
        };
        static ORACLE: Cell<bool> = const { Cell::new(false) };
    }

    fn update(f: impl FnOnce(&mut Census)) {
        CENSUS.with(|c| {
            let mut v = c.get();
            f(&mut v);
            c.set(v);
        });
    }

    pub(crate) fn read(n: usize) {
        update(|c| c.read += n);
    }

    pub(crate) fn anchored_hit() {
        update(|c| c.anchored_hits += 1);
    }

    pub(crate) fn checked() {
        update(|c| c.checked += 1);
    }

    pub(crate) fn inserted_empty_head(body_len: usize, scanned: usize) {
        update(|c| {
            c.back += scanned;
            if body_len == 0 {
                c.genuine += 1;
            } else {
                c.conditional += 1;
            }
        });
    }

    pub(crate) fn oracle() -> bool {
        ORACLE.with(Cell::get)
    }

    /// Runs `f` with the census at zero and the oracle as `oracle`, and answers its value
    /// with the census. The thread's oracle and census are restored when `f` returns or
    /// unwinds.
    pub(crate) fn observe<R>(oracle: bool, f: impl FnOnce() -> R) -> (R, Census) {
        struct Reset {
            oracle: bool,
            census: Census,
        }
        impl Drop for Reset {
            fn drop(&mut self) {
                ORACLE.with(|c| c.set(self.oracle));
                CENSUS.with(|c| c.set(self.census));
            }
        }
        let reset = Reset {
            oracle: ORACLE.with(|c| c.replace(oracle)),
            census: CENSUS.with(|c| c.replace(Census::default())),
        };
        let r = f();
        let seen = CENSUS.with(Cell::get);
        drop(reset);
        (r, seen)
    }
}

/// Only partial multi-literal selections need a second copy of the literals.
/// Offsets remain valid across growth and retirement. Neither the clause ID
/// nor the width of a head limits the total number of selected literals.
#[derive(Clone, Default)]
struct Maxima {
    ranges: FxHashMap<u32, std::ops::Range<usize>>,
    lits: Vec<Lit>,
}

impl Maxima {
    const ENTRY: usize = size_of::<(u32, std::ops::Range<usize>)>();

    fn bytes(&self) -> usize {
        size_of::<Self>()
            + hash_table_bytes(self.ranges.capacity(), Self::ENTRY)
            + self.lits.capacity() * size_of::<Lit>()
    }

    fn growth(current: Option<&Self>, n: usize) -> Option<usize> {
        let empty = Self::default();
        let m = current.unwrap_or(&empty);
        let table = hash_table_grow_bound(m.ranges.len(), m.ranges.capacity(), 1, Self::ENTRY)?;
        let end = m.lits.len().checked_add(n)?;
        let payload = if end > m.lits.capacity() {
            let cap = end.max(m.lits.capacity().checked_mul(2)?);
            std::alloc::Layout::array::<Lit>(cap).ok()?.size()
        } else {
            0
        };
        table
            .checked_add(payload)?
            .checked_add(if current.is_none() {
                size_of::<Self>()
            } else {
                0
            })
    }

    fn append(&mut self, id: u32, max: &[Lit]) {
        let start = self.lits.len();
        let end = start + max.len();
        if end > self.lits.capacity() {
            self.lits
                .reserve_exact(end.max(self.lits.capacity() * 2) - start);
        }
        self.lits.extend_from_slice(max);
        self.ranges.insert(id, start..end);
    }
}

/// A context's clause store, with the indexes the rules read.
#[derive(Default)]
pub struct Store {
    pub clauses: Vec<Stored>,
    /// the clauses waiting for the rules, by length, shortest first
    queue: std::collections::BinaryHeap<std::cmp::Reverse<(u32, u32)>>,
    /// the processed clauses by each of their maximal literals over x
    pub by_x: FxHashMap<Ex, Vec<u32>>,
    /// the processed clauses whose maximal literal is over `f_e(x)`, by e
    pub by_f: FxHashMap<Ex, Vec<u32>>,
    /// the processed clauses whose maximal literal is over a successor term, by that
    /// literal, so that the premises of one literal are found without the others of its
    /// term
    by_succ: FxHashMap<Lit, Vec<u32>>,
    /// the bytes that processing added to the indexes beyond what [`Store::add`]
    /// answered, which [`Store::take_grown`] hands to the run's estimate
    #[cfg(test)]
    grown: usize,
    /// the processed clauses whose maximal literal is a role literal `s(x, f(x))`, by s
    pub by_rl: FxHashMap<u32, Vec<u32>>,
    /// the processed clauses whose maximal literal is an atom over a successor term that is
    /// in a disjointness set, by the term's function symbol: the certificates that two
    /// successor terms differ
    pub by_cert: FxHashMap<Ex, Vec<u32>>,
    /// the clauses with an equality or an inequality of successor terms in the head, by
    /// each term's function symbol, which a new certificate simplifies
    by_eq: FxHashMap<Ex, Vec<u32>>,
    /// the processed clauses whose head is over y alone, and in a rooted run those that
    /// go to the predecessors, which the rules list
    pub preds: Vec<u32>,
    /// in a rooted run, the maximal literals of each processed clause that has more than
    /// one, whose first is [`Stored::max`]
    multi: Option<Box<Maxima>>,
    /// in a rooted run, the processed clauses by each of their maximal interned literals
    pub by_xl: FxHashMap<Lit, Vec<u32>>,
    /// in a rooted run, the processed clauses by the terms of their maximal literals
    pub terms: Option<Box<ByTerm>>,
    /// in a rooted run, the processed clauses by each ground literal of their bodies, which
    /// the Join rule resolves
    pub by_ground: FxHashMap<Lit, Vec<u32>>,
    /// every clause by each literal of its head, for the clauses a new one subsumes
    by_lit: FxHashMap<Lit, Vec<u32>>,
    /// All body occurrences in clause order, including clauses with a nonempty
    /// head. A conditional contradiction can retire either kind of clause.
    by_body: FxHashMap<Lit, Vec<u32>>,
    /// every clause by the last literal of its head, which is the most specific, for
    /// whether a new one is subsumed
    by_last: FxHashMap<Lit, Vec<Cand>>,
    hot: Option<Box<HotPosting>>,
    /// Large backward retirements publish one replacement bitmap.
    retired: Vec<u64>,
    /// A stopped insertion can leave its unpublished ID at posting tails. Readers
    /// exclude it, and a later insertion removes those tails before reusing the ID.
    staged_postings: Option<(Clause, usize)>,
    /// the clauses with an empty head that [`Store::by_anchor`] does not hold: those with
    /// an empty body too, and every clause with an empty head that a store inserted while
    /// [`anchor_contradictions`] was off
    empty: Vec<Cand>,
    /// the clauses with an empty head and a nonempty body, each under one literal of its
    /// body, its anchor ([`Store::anchor`]), for whether a new clause is subsumed (item
    /// 1525). A clause `B → ⊥` subsumes a clause only when `B` is in that clause's body, so
    /// its anchor is there too, and the search reads only the buckets of the new clause's
    /// body literals
    by_anchor: FxHashMap<Lit, Vec<Cand>>,
    /// exact heap bytes owned by this store across `clauses`, `c.lits`, `queue`, `preds`,
    /// `empty`, all index maps and their inner vectors, `multi`, and `terms`
    owned_bytes: usize,
    /// whether a stop of the run cut off an inference of the rules, whose conclusions the
    /// store may lack
    pub interrupted: bool,
    /// the clause that [`Store::next_prepare_id`] prepared last and whether it joins the
    /// Pred list, which [`Store::next_commit`] takes instead of reading the head again
    prepared: Option<(u32, bool)>,
}

impl Clone for Store {
    fn clone(&self) -> Store {
        let mut copy = Store {
            clauses: self.clauses.clone(),
            queue: self.queue.clone(),
            by_x: self.by_x.clone(),
            by_f: self.by_f.clone(),
            by_succ: self.by_succ.clone(),
            #[cfg(test)]
            grown: self.grown,
            by_rl: self.by_rl.clone(),
            by_cert: self.by_cert.clone(),
            by_eq: self.by_eq.clone(),
            preds: self.preds.clone(),
            multi: self.multi.clone(),
            by_xl: self.by_xl.clone(),
            terms: self.terms.clone(),
            by_ground: self.by_ground.clone(),
            by_lit: self.by_lit.clone(),
            by_body: self.by_body.clone(),
            by_last: self.by_last.clone(),
            hot: self.hot.clone(),
            retired: self.retired.clone(),
            staged_postings: self.staged_postings.clone(),
            empty: self.empty.clone(),
            by_anchor: self.by_anchor.clone(),
            owned_bytes: 0,
            interrupted: self.interrupted,
            prepared: self.prepared,
        };
        copy.owned_bytes = copy.compute_bytes();
        copy
    }
}

impl Store {
    pub fn bytes(&self) -> usize {
        self.owned_bytes
    }

    pub(super) fn is_dead(&self, id: usize) -> bool {
        self.clauses[id].dead
            || self
                .retired
                .get(id / 64)
                .is_some_and(|w| w & (1 << (id % 64)) != 0)
    }

    #[cfg(test)]
    pub(super) fn live_clauses(&self) -> impl Iterator<Item = &Stored> {
        self.clauses
            .iter()
            .enumerate()
            .filter_map(|(id, s)| (!self.is_dead(id)).then_some(s))
    }

    /// Only an uncommitted insertion can have the next clause ID at a posting's tail.
    fn published_ids(ids: &[u32], len: usize) -> &[u32] {
        match ids.split_last() {
            Some((&id, rest)) if id as usize == len => rest,
            _ => ids,
        }
    }

    pub(super) fn equality_ids(&self, key: Ex) -> &[u32] {
        self.by_eq
            .get(&key)
            .map_or(&[], |ids| Self::published_ids(ids, self.clauses.len()))
    }

    /// Full independent scan of every heap allocation owned by this store (including
    /// scanning `ByTerm`'s inner maps independently of its cached counter).
    fn compute_bytes(&self) -> usize {
        self.clauses.capacity() * std::mem::size_of::<Stored>()
            + self
                .clauses
                .iter()
                .map(|s| s.c.literal_heap())
                .sum::<usize>()
            + self.queue.capacity() * std::mem::size_of::<std::cmp::Reverse<(u32, u32)>>()
            + self.preds.capacity() * std::mem::size_of::<u32>()
            + self.empty.capacity() * std::mem::size_of::<Cand>()
            + map_vec_bytes(&self.by_x)
            + map_vec_bytes(&self.by_f)
            + map_vec_bytes(&self.by_succ)
            + map_vec_bytes(&self.by_rl)
            + map_vec_bytes(&self.by_cert)
            + self.retired.capacity() * size_of::<u64>()
            + self
                .staged_postings
                .as_ref()
                .map_or(0, |(c, _)| c.literal_heap())
            + map_vec_bytes(&self.by_eq)
            + map_vec_bytes(&self.by_lit)
            + map_vec_bytes(&self.by_body)
            + self.hot.as_deref().map_or(0, HotPosting::bytes)
            + map_vec_bytes(&self.by_last)
            + map_vec_bytes(&self.by_anchor)
            + self.multi.as_deref().map_or(0, Maxima::bytes)
            + map_vec_bytes(&self.by_xl)
            + self.terms.as_deref().map_or(0, ByTerm::scan_bytes)
            + map_vec_bytes(&self.by_ground)
    }

    /// Full independent scan of every heap allocation owned by this store, for invariant
    /// assertions and tests.
    #[cfg(test)]
    pub(super) fn scan_bytes(&self) -> usize {
        self.compute_bytes()
    }

    pub fn is_idle(&self) -> bool {
        self.queue.is_empty() && !self.interrupted
    }

    /// Number of entries currently resident in the clause processing heap (including
    /// any dead entries not yet popped by [`Store::peek_live`]).
    #[inline]
    pub(super) fn queue_len(&self) -> usize {
        self.queue.len()
    }

    /// Asserts item 712's layout of the buckets that the search for a subsuming clause
    /// reads: every clause has one entry, in [`Store::empty`] when its head is empty and in
    /// the bucket of its last head literal otherwise, each bucket's ids increase, an entry
    /// carries its clause's signature, and an entry whose hint says dead is a dead clause's.
    #[cfg(test)]
    pub(super) fn check_cands(&self) {
        let mut seen = vec![0u8; self.clauses.len()];
        let mut bucket = |key: Option<Lit>, b: &[Cand]| {
            assert!(b.windows(2).all(|w| w[0].id < w[1].id), "{key:?} unsorted");
            for e in b {
                let s = &self.clauses[e.id as usize];
                assert_eq!(s.c.head().last().copied(), key, "{} under {key:?}", e.id);
                assert_eq!(e.sig, s.sig, "{} signature", e.id);
                assert!(
                    !e.dead || self.is_dead(e.id as usize),
                    "{} hinted dead but live",
                    e.id
                );
                seen[e.id as usize] += 1;
            }
        };
        bucket(None, &self.empty);
        for b in self.by_anchor.values() {
            bucket(None, b);
        }
        for (l, b) in &self.by_last {
            bucket(Some(*l), b);
        }
        assert!(seen.iter().all(|&n| n == 1), "a clause without one entry");
    }

    /// Whether a live clause of the store subsumes `(body, head)`, by a scan of every
    /// clause, which [`Store::subsumed_parts`] must answer the same as.
    #[cfg(test)]
    fn subsumed_by_every(&self, body: &[Lit], head: &[Lit]) -> bool {
        self.clauses
            .iter()
            .enumerate()
            .any(|(i, s)| !self.is_dead(i) && subset(s.c.body(), body) && subset(s.c.head(), head))
    }

    /// Whether a live clause of the store is the unit `→ l`, and one the root delivered when
    /// `fact` is set (item 1406).
    ///
    /// Only the newest clause whose last head literal is `l` is inspected, so the check takes
    /// constant time however many retired clauses share the bucket. Every insertion path
    /// rejects a clause that a live clause subsumes, and a live unit `→ l` subsumes every
    /// clause with `l` in its head, so no clause enters `by_last[l]` after a live unit `→ l`
    /// until that unit is retired. Retired clauses never become live again, and provenance
    /// upgrades change `fact` in place. A live unit `→ l` is therefore always the last entry
    /// of `by_last[l]`.
    pub(super) fn holds_unit(&self, l: Lit, fact: bool) -> bool {
        let Some(last) = self.by_last.get(&l).and_then(|ids| ids.last()) else {
            return false;
        };
        let s = &self.clauses[last.id as usize];
        !self.is_dead(last.id as usize)
            && s.c.body().is_empty()
            && s.c.head() == [l]
            && (!fact || s.fact)
    }

    /// The anchor under which [`Store::by_anchor`] keeps a clause with an empty head and
    /// the sorted body `body`, `None` when the clause goes to [`Store::empty`]: the body
    /// literal whose bucket holds the fewest clauses, the greatest of those, so that the
    /// buckets stay even. The choice reads only the store, so the bound that admits an
    /// insertion and the insertion choose the same anchor.
    fn anchor(&self, body: &[Lit], read: &mut impl FnMut() -> Option<()>) -> Option<Option<Lit>> {
        if body.is_empty() || !anchor_contradictions() {
            return Some(None);
        }
        let held = |l: &Lit| self.by_anchor.get(l).map_or(0, Vec::len);
        let mut best = body[0];
        let mut least = held(&best);
        for l in &body[1..] {
            read()?;
            let n = held(l);
            if n <= least {
                best = *l;
                least = n;
            }
        }
        Some(Some(best))
    }

    /// Whether a clause of the store that is not dead subsumes `(body, head)`, whose
    /// signature is `sig`: a clause that does has an empty head and an empty body, or an
    /// empty head and its anchor in `body`, or its last head literal in `head`.
    #[cfg(test)]
    fn subsumed_parts(&self, body: &[Lit], head: &[Lit], sig: u64) -> bool {
        let found = self.subsumed_indexed(body, head, sig);
        #[cfg(test)]
        if anchor_probe::oracle() {
            assert_eq!(
                found,
                self.subsumed_by_scan(body, head, sig),
                "item 1525's search differs from the scan for {body:?} -> {head:?}"
            );
            anchor_probe::checked();
        }
        found
    }

    /// Asserts item 1525's layout: every clause with an empty head is in exactly one of
    /// [`Store::empty`] and the buckets of [`Store::by_anchor`], a clause in a bucket has a
    /// nonempty body that holds the bucket's literal, a clause with an empty body is in the
    /// list, and the store's byte count is its scan's.
    #[cfg(test)]
    pub(super) fn check_anchor_layout(&self) {
        let mut seen = vec![0u8; self.clauses.len()];
        for e in &self.empty {
            assert!(
                self.clauses[e.id as usize].c.head().is_empty(),
                "{} in the list",
                e.id
            );
            seen[e.id as usize] += 1;
        }
        for (l, ids) in &self.by_anchor {
            for e in ids {
                let c = &self.clauses[e.id as usize].c;
                assert!(c.head().is_empty(), "{} under {l:?} has a head", e.id);
                assert!(
                    c.body().contains(l),
                    "{} is under {l:?} outside its body",
                    e.id
                );
                seen[e.id as usize] += 1;
            }
        }
        for (i, s) in self.clauses.iter().enumerate() {
            let want = u8::from(s.c.head().is_empty());
            assert_eq!(seen[i], want, "clause {i} is held {} times", seen[i]);
            if s.c.head().is_empty() && s.c.body().is_empty() {
                assert!(
                    self.empty.iter().any(|e| e.id == i as u32),
                    "the empty clause {i}"
                );
            }
        }
        assert_eq!(self.bytes(), self.scan_bytes());
    }

    /// The clauses that [`Store::by_anchor`] holds.
    #[cfg(test)]
    pub(super) fn anchored(&self) -> usize {
        self.by_anchor.values().map(Vec::len).sum()
    }

    /// [`Store::subsumed_parts`] by the indexes.
    #[cfg(test)]
    fn subsumed_indexed(&self, body: &[Lit], head: &[Lit], sig: u64) -> bool {
        let check = |ids: &[Cand]| {
            ids.iter().any(|&e| {
                e.may_subsume(sig) && {
                    let s = &self.clauses[e.id as usize];
                    !self.is_dead(e.id as usize)
                        && subset(s.c.body(), body)
                        && subset(s.c.head(), head)
                }
            })
        };
        #[cfg(test)]
        anchor_probe::read(self.empty.len());
        if check(&self.empty) {
            return true;
        }
        if !self.by_anchor.is_empty()
            && body.iter().any(|l| {
                self.by_anchor.get(l).is_some_and(|ids| {
                    #[cfg(test)]
                    anchor_probe::read(ids.len());
                    let hit = check(ids);
                    #[cfg(test)]
                    if hit {
                        anchor_probe::anchored_hit();
                    }
                    hit
                })
            })
        {
            return true;
        }
        head.iter()
            .any(|l| self.by_last.get(l).is_some_and(|ids| check(ids)))
    }

    /// The answer of [`Store::subsumed_parts`] by the scan that item 1525 replaced, every
    /// clause with an empty head and then the buckets of `by_last`, as the oracle of the
    /// tests.
    #[cfg(test)]
    pub(super) fn subsumed_by_scan(&self, body: &[Lit], head: &[Lit], sig: u64) -> bool {
        let ok = |id: usize| {
            let s = &self.clauses[id];
            s.sig & !sig == 0
                && !self.is_dead(id)
                && subset(s.c.body(), body)
                && subset(s.c.head(), head)
        };
        self.clauses
            .iter()
            .enumerate()
            .any(|(id, s)| s.c.head().is_empty() && ok(id))
            || head.iter().any(|l| {
                self.by_last
                    .get(l)
                    .is_some_and(|ids| ids.iter().any(|e| ok(e.id as usize)))
            })
    }

    /// Whether a clause of the store that is not dead subsumes `c`, whose signature is
    /// `sig`, as [`Store::subsumed_parts`] searches for one: a clause that does has an
    /// empty head and an empty body, or an empty head and its anchor in `c`'s body, or its
    /// last head literal in `c`'s head.
    #[cfg(test)]
    pub(super) fn subsumed(&self, c: &Clause, sig: u64) -> bool {
        self.subsumed_parts(c.body(), c.head(), sig)
    }

    /// [`Store::subsumed_parts`] of a sorted body and head without repeats, telling `read`
    /// of each candidate it reads and of each literal that a comparison steps over, for
    /// item 1280's meter, and `None` once read answers false.
    pub(super) fn subsumed_with(
        &self,
        body: &[Lit],
        head: &[Lit],
        sig: u64,
        read: &mut dyn FnMut(usize) -> bool,
    ) -> Option<bool> {
        let found = self.subsumed_with_indexed(body, head, sig, read);
        #[cfg(test)]
        if anchor_probe::oracle()
            && let Some(f) = found
        {
            assert_eq!(
                f,
                self.subsumed_by_scan(body, head, sig),
                "item 1525's metered search differs from the scan for {body:?} -> {head:?}"
            );
            anchor_probe::checked();
        }
        found
    }

    /// [`Store::subsumed_with`] by the indexes.
    fn subsumed_with_indexed(
        &self,
        body: &[Lit],
        head: &[Lit],
        sig: u64,
        read: &mut dyn FnMut(usize) -> bool,
    ) -> Option<bool> {
        let check = |key, ids: &[Cand], read: &mut dyn FnMut(usize) -> bool| -> Option<bool> {
            for (block, group) in self.groups(key, ids) {
                if let Some(b) = block {
                    if !read(1) {
                        return None;
                    }
                    if !b.forward(sig, body.len(), head.len()) {
                        continue;
                    }
                }
                for &e in group {
                    if !read(1) {
                        return None;
                    }
                    if e.may_subsume_len(sig, body.len(), head.len()) {
                        let s = &self.clauses[e.id as usize];
                        if !self.is_dead(e.id as usize)
                            && subset_with(s.c.body(), body, read)?
                            && subset_with(s.c.head(), head, read)?
                        {
                            return Some(true);
                        }
                    }
                }
            }
            Some(false)
        };
        #[cfg(test)]
        anchor_probe::read(self.empty.len());
        if check(None, &self.empty, read)? {
            return Some(true);
        }
        if !self.by_anchor.is_empty() {
            for l in body {
                if !read(1) {
                    return None;
                }
                if let Some(ids) = self.by_anchor.get(l) {
                    #[cfg(test)]
                    anchor_probe::read(ids.len());
                    if check(None, ids, read)? {
                        #[cfg(test)]
                        anchor_probe::anchored_hit();
                        return Some(true);
                    }
                }
            }
        }
        for l in head {
            if !read(1) {
                return None;
            }
            if let Some(ids) = self.by_last.get(l)
                && check(Some(*l), ids, read)?
            {
                return Some(true);
            }
        }
        Some(false)
    }

    /// Whether a live clause `s` of the store subsumes `(body, head)` (sorted, without
    /// repeats, signature `sig`) and satisfies `ok(s, meter, out)` (item 1435).
    ///
    /// Scans each candidate bucket in reverse (newest/strongest clauses first), debiting
    /// each visited entry via `meter.read(1, out)` so nested `subset_with` and stability
    /// polls stay strictly within the [`super::dl_rules::METER_CHECK`] cadence. Returns
    /// `Some((hit, reads))` or `None` once `meter` stops on cancellation or run bounds.
    pub(super) fn subsumed_where_with<S, F>(
        &self,
        body: &[Lit],
        head: &[Lit],
        sig: u64,
        meter: &super::dl_rules::Meter,
        out: &S,
        mut ok: F,
    ) -> Option<(bool, usize)>
    where
        S: Sink + ?Sized,
        F: FnMut(&Stored, &super::dl_rules::Meter, &S, &mut usize) -> Option<bool>,
    {
        let mut reads = 0usize;
        let check = |key,
                     ids: &[Cand],
                     head_prefix: &[Lit],
                     ok: &mut F,
                     reads: &mut usize|
         -> Option<bool> {
            let max_b = body.len();
            let max_h = head_prefix.len();
            for (block, group) in self.groups(key, ids).rev() {
                if let Some(b) = block {
                    if !meter.read(1, out) {
                        return None;
                    }
                    *reads += 1;
                    if !b.forward(sig, max_b, max_h) {
                        continue;
                    }
                }
                for &e in group.iter().rev() {
                    if !meter.read(1, out) {
                        return None;
                    }
                    *reads += 1;
                    if !e.may_subsume_len(sig, max_b, max_h) {
                        continue;
                    }
                    let s = &self.clauses[e.id as usize];
                    if !self.is_dead(e.id as usize) {
                        let mut step = |n| {
                            if !meter.read(n, out) {
                                return false;
                            }
                            *reads += n;
                            true
                        };
                        if subset_with(s.c.body(), body, &mut step)?
                            && subset_with(s.c.head(), head_prefix, &mut step)?
                            && ok(s, meter, out, reads)?
                        {
                            return Some(true);
                        }
                    }
                }
            }
            Some(false)
        };
        let mut empty_reads = 0usize;
        #[cfg(test)]
        anchor_probe::read(self.empty.len());
        if check(None, &self.empty, &[], &mut ok, &mut empty_reads)? {
            return Some((true, 1));
        }
        if !self.by_anchor.is_empty() {
            for l in body {
                if !meter.read(1, out) {
                    return None;
                }
                if let Some(ids) = self.by_anchor.get(l) {
                    #[cfg(test)]
                    anchor_probe::read(ids.len());
                    if check(None, ids, &[], &mut ok, &mut empty_reads)? {
                        #[cfg(test)]
                        anchor_probe::anchored_hit();
                        return Some((true, 1));
                    }
                }
            }
        }
        // Fast O(|head|) unit pass: a live unit `→ l` is always the last entry of `by_last[l]`.
        for &l in head {
            if !meter.read(1, out) {
                return None;
            }
            reads += 1;
            if let Some(&e) = self.by_last.get(&l).and_then(|ids| ids.last())
                && e.body_len == 0
                && e.head_len == 1
                && !e.dead
            {
                let s = &self.clauses[e.id as usize];
                if !self.is_dead(e.id as usize)
                    && s.c.body().is_empty()
                    && s.c.head() == [l]
                    && ok(s, meter, out, &mut reads)?
                {
                    return Some((true, reads));
                }
            }
        }
        // Scan `by_last` in reverse head order so exact copies and large subsumers hit first,
        // bounding each bucket by the prefix length `k + 1` (every literal of a clause in
        // `by_last[head[k]]` is `<= head[k]`).
        for (k, l) in head.iter().enumerate().rev() {
            if !meter.read(1, out) {
                return None;
            }
            reads += 1;
            if let Some(ids) = self.by_last.get(l) {
                // If the tail entry is a live unit `→ l`, the unit pass above already tested
                // `ok` on it and backward subsumption retired every earlier entry in `ids`.
                if let Some(&e) = ids.last()
                    && e.body_len == 0
                    && e.head_len == 1
                    && !e.dead
                {
                    let s = &self.clauses[e.id as usize];
                    if !self.is_dead(e.id as usize) && s.c.body().is_empty() && s.c.head() == [*l] {
                        continue;
                    }
                }
                if check(Some(*l), ids, &head[..=k], &mut ok, &mut reads)? {
                    return Some((true, reads));
                }
            }
        }
        Some((false, reads))
    }

    /// Metered subsumption lookup for a sorted, deduplicated, non-empty empty-body clause
    /// `→ head` with signature `sig`. Returns `Some(Some(id))` with a live subsumer (either
    /// a strict subsumer or the unique live exact duplicate), `Some(None)` if no live clause
    /// subsumes `→ head`, or `None` once `meter` stops on cancellation or run bounds.
    fn subsumer_empty_body_metered(
        &self,
        head: &[Lit],
        sig: u64,
        read: &mut dyn FnMut(usize) -> bool,
    ) -> Option<Option<u32>> {
        let find_in = |key,
                       ids: &[Cand],
                       head_prefix: &[Lit],
                       read: &mut dyn FnMut(usize) -> bool|
         -> Option<Option<u32>> {
            let max_h = head_prefix.len();
            for (block, group) in self.groups(key, ids).rev() {
                if let Some(b) = block {
                    if !read(1) {
                        return None;
                    }
                    if !b.forward(sig, 0, max_h) {
                        continue;
                    }
                }
                for &e in group.iter().rev() {
                    if !read(1) {
                        return None;
                    }
                    if !e.may_subsume_len(sig, 0, max_h) {
                        continue;
                    }
                    let s = &self.clauses[e.id as usize];
                    if !self.is_dead(e.id as usize)
                        && s.c.body().is_empty()
                        && subset_with(s.c.head(), head_prefix, read)?
                    {
                        return Some(Some(e.id));
                    }
                }
            }
            Some(None)
        };
        #[cfg(test)]
        anchor_probe::read(self.empty.len());
        let found = (|| -> Option<Option<u32>> {
            if let Some(id) = find_in(None, &self.empty, &[], read)? {
                return Some(Some(id));
            }
            // Fast O(|head|) unit check: a live unit `→ l` is always the tail of `by_last[l]`.
            for &l in head {
                if !read(1) {
                    return None;
                }
                if let Some(&e) = self.by_last.get(&l).and_then(|ids| ids.last())
                    && e.body_len == 0
                    && e.head_len == 1
                    && !e.dead
                {
                    let s = &self.clauses[e.id as usize];
                    if !self.is_dead(e.id as usize) && s.c.body().is_empty() && s.c.head() == [l] {
                        return Some(Some(e.id));
                    }
                }
            }
            // Any subsumer of a unit `→ l` is either `→ ⊥` (checked in `self.empty`) or
            // `→ l` itself (checked in the unit pass above).
            if head.len() <= 1 {
                return Some(None);
            }
            // Multi-head subsumers with empty body have head length `2..=k + 1` in
            // `by_last[head[k]]` for `k >= 1` (`k == 0` can only hold a unit, checked above).
            for k in 1..head.len() {
                if !read(1) {
                    return None;
                }
                if let Some(ids) = self.by_last.get(&head[k])
                    && let Some(id) = find_in(Some(head[k]), ids, &head[..=k], read)?
                {
                    return Some(Some(id));
                }
            }
            Some(None)
        })();
        #[cfg(test)]
        if anchor_probe::oracle()
            && let Some(ref f) = found
        {
            assert_eq!(
                f.is_some(),
                self.subsumed_by_scan(&[], head, sig),
                "subsumer_empty_body_metered differs from scan for [] -> {head:?}"
            );
            anchor_probe::checked();
        }
        found
    }

    /// Peak allocation for publishing the clause indexes after choosing its anchor.
    fn add_index_growth_bound(
        &self,
        body: &[Lit],
        head: &[Lit],
        anchor: Option<Lit>,
        read: &mut impl FnMut() -> Option<()>,
    ) -> Option<usize> {
        let mut bound = vec_grow_bound(&self.clauses)?;
        if self.queue.len() >= self.queue.capacity() {
            let q = next_vec_cap(
                self.queue.capacity(),
                std::mem::size_of::<std::cmp::Reverse<(u32, u32)>>(),
            )?
            .checked_mul(std::mem::size_of::<std::cmp::Reverse<(u32, u32)>>())?;
            bound = bound.checked_add(q)?;
        }
        match head.last() {
            None => match anchor {
                None => bound = bound.checked_add(vec_grow_bound(&self.empty)?)?,
                Some(a) => bound = bound.checked_add(map_vec_push_bound(&self.by_anchor, &a)?)?,
            },
            Some(l) => bound = bound.checked_add(map_vec_push_bound(&self.by_last, l)?)?,
        }
        let new_vec =
            next_vec_cap(0, std::mem::size_of::<u32>())?.checked_mul(std::mem::size_of::<u32>())?;
        let mut new_body_keys = 0usize;
        for l in body {
            read()?;
            let extra = if let Some(ids) = self.by_body.get(l) {
                vec_grow_bound(ids)?
            } else {
                new_body_keys = new_body_keys.checked_add(1)?;
                new_vec
            };
            bound = bound.checked_add(extra)?;
        }
        bound = bound.checked_add(hash_table_grow_bound(
            self.by_body.len(),
            self.by_body.capacity(),
            new_body_keys,
            size_of::<(Lit, Vec<u32>)>(),
        )?)?;
        let mut new_lit_keys = 0usize;
        let mut new_eq_keys = 0usize;
        for &l in head {
            read()?;
            if let Some(v) = self.by_lit.get(&l) {
                bound = bound.checked_add(vec_grow_bound(v)?)?;
            } else {
                new_lit_keys += 1;
                bound = bound.checked_add(new_vec)?;
            }
            if matches!(l.kind(), EQ | NE)
                && let Term::Fun(g) = l.term()
            {
                for f in [l.fun(), g] {
                    if let Some(v) = self.by_eq.get(&f) {
                        bound = bound.checked_add(vec_grow_bound(v)?)?;
                    } else {
                        new_eq_keys += 1;
                        bound = bound.checked_add(new_vec)?;
                    }
                }
            }
        }
        bound = bound.checked_add(hash_table_grow_bound(
            self.by_lit.len(),
            self.by_lit.capacity(),
            new_lit_keys,
            std::mem::size_of::<(Lit, Vec<u32>)>(),
        )?)?;
        bound = bound.checked_add(hash_table_grow_bound(
            self.by_eq.len(),
            self.by_eq.capacity(),
            new_eq_keys,
            std::mem::size_of::<(Ex, Vec<u32>)>(),
        )?)?;
        Some(bound)
    }

    fn index_preflight<S: Sink>(
        &self,
        body: &[Lit],
        head: &[Lit],
        scan: &mut Scan,
        out: &mut S,
    ) -> Option<(Option<Lit>, usize)> {
        let mut stopped = false;
        let mut read = || {
            stopped = !scan.read(1, out);
            (!stopped).then_some(())
        };
        let anchor = if head.is_empty() {
            self.anchor(body, &mut read)?
        } else {
            None
        };
        let bound = self.add_index_growth_bound(body, head, anchor, &mut read);
        if bound.is_none() && !stopped {
            out.speculative_overflow();
        }
        Some((anchor, bound?))
    }

    #[cfg(test)]
    fn add_growth_bound(&self, c: &Clause) -> Option<usize> {
        let anchor = self.anchor(c.body(), &mut || Some(()))?;
        c.literal_heap().checked_add(self.add_index_growth_bound(
            c.body(),
            c.head(),
            anchor,
            &mut || Some(()),
        )?)
    }

    /// Inserts an unsubsumed clause `c` with signature `sig`, marking backward-subsumed
    /// clauses dead, and returns the exact retained byte increase.
    #[cfg(test)]
    fn add_unchecked(
        &mut self,
        c: Clause,
        sig: u64,
        fact: bool,
        from_root: bool,
        weight_heads: bool,
    ) -> usize {
        // the clauses it subsumes have every literal of its head
        match c.head().first() {
            Some(l) => {
                let pick = c
                    .head()
                    .iter()
                    .min_by_key(|l| self.by_lit.get(l).map_or(0, |v| v.len()))
                    .unwrap_or(l);
                if let Some(weaker) = self.by_lit.get(pick) {
                    for &i in Self::published_ids(weaker, self.clauses.len()) {
                        if self.is_dead(i as usize) {
                            continue;
                        }
                        let s = &mut self.clauses[i as usize];
                        if sig & !s.sig == 0 && c.subsumes(&s.c) {
                            s.dead = true;
                            retire_x_succ(s, self.terms.as_deref_mut());
                            hint_dead(
                                &mut self.by_last,
                                &mut self.by_anchor,
                                &mut self.empty,
                                s.c.body(),
                                s.c.head(),
                                i,
                            );
                        }
                    }
                }
            }
            None => {
                #[cfg(test)]
                anchor_probe::inserted_empty_head(c.body().len(), self.clauses.len());
                for i in 0..self.clauses.len() {
                    if self.is_dead(i) {
                        continue;
                    }
                    let s = &mut self.clauses[i];
                    if sig & !s.sig == 0 && c.subsumes(&s.c) {
                        s.dead = true;
                        retire_x_succ(s, self.terms.as_deref_mut());
                        hint_dead(
                            &mut self.by_last,
                            &mut self.by_anchor,
                            &mut self.empty,
                            s.c.body(),
                            s.c.head(),
                            i as u32,
                        );
                    }
                }
            }
        }
        let anchor = self.anchor(c.body(), &mut || Some(())).unwrap();
        let mut postings = 0;
        for &l in c.head() {
            postings += self.stage_literal(l);
        }
        for &l in c.body() {
            postings += map_vec_push(&mut self.by_body, l, self.clauses.len() as u32);
        }
        self.owned_bytes += postings;
        postings + self.insert(c, sig, fact, from_root, weight_heads, anchor)
    }

    fn stage_literal(&mut self, l: Lit) -> usize {
        let id = self.clauses.len() as u32;
        let mut delta = map_vec_push(&mut self.by_lit, l, id);
        if matches!(l.kind(), EQ | NE)
            && let Term::Fun(g) = l.term()
        {
            for f in [l.fun(), g] {
                delta += map_vec_push_dedup(&mut self.by_eq, f, id);
            }
        }
        delta
    }

    fn discard_staged_postings(&mut self, mut read: impl FnMut() -> bool) -> Option<usize> {
        let Some((c, remaining)) = &mut self.staged_postings else {
            return Some(0);
        };
        let id = self.clauses.len() as u32;
        while *remaining > 0 {
            if !read() {
                return None;
            }
            *remaining -= 1;
            if *remaining >= c.head().len() {
                let l = c.body()[*remaining - c.head().len()];
                let tail = self.by_body.get_mut(&l).unwrap().pop();
                debug_assert_eq!(tail, Some(id));
                continue;
            }
            let l = c.head()[*remaining];
            let tail = self.by_lit.get_mut(&l).unwrap().pop();
            debug_assert_eq!(tail, Some(id));
            if matches!(l.kind(), EQ | NE)
                && let Term::Fun(g) = l.term()
            {
                for f in [l.fun(), g] {
                    let ids = self.by_eq.get_mut(&f).unwrap();
                    if ids.last() == Some(&id) {
                        ids.pop();
                    }
                }
            }
        }
        let bytes = c.literal_heap();
        self.staged_postings = None;
        self.owned_bytes -= bytes;
        Some(bytes)
    }

    fn clear_staged_postings<S: Sink>(&mut self, scan: &mut Scan, out: &mut S) -> bool {
        let Some(bytes) = self.discard_staged_postings(|| scan.read(1, out)) else {
            return false;
        };
        if bytes > 0 {
            out.credit_dl(bytes);
        }
        true
    }

    fn insert(
        &mut self,
        c: Clause,
        sig: u64,
        fact: bool,
        from_root: bool,
        weight_heads: bool,
        anchor: Option<Lit>,
    ) -> usize {
        let id = self.clauses.len() as u32;
        let mut delta = c.literal_heap();
        let cand = Cand::new(&c, sig, id);
        match c.head().last() {
            None => match anchor {
                None => delta += vec_push_delta(&mut self.empty, cand),
                Some(a) => delta += map_vec_push(&mut self.by_anchor, a, cand),
            },
            Some(&l) => {
                // `holds_unit` reads only the last entry, so a live unit `→ l` never has a
                // clause appended after it: the subsumption check before every insert
                // rejects any clause with `l` in its head while that unit lives
                debug_assert!(
                    self.by_last
                        .get(&l)
                        .and_then(|ids| ids.last())
                        .is_none_or(|e| {
                            let s = &self.clauses[e.id as usize];
                            self.is_dead(e.id as usize)
                                || !s.c.body().is_empty()
                                || s.c.head() != [l]
                        }),
                    "a clause is appended after a live unit of its by_last bucket"
                );
                delta += map_vec_push(&mut self.by_last, l, cand);
            }
        }
        let q_cap = self.queue.capacity();
        self.queue
            .push(std::cmp::Reverse((priority(&c, weight_heads), id)));
        delta +=
            (self.queue.capacity() - q_cap) * std::mem::size_of::<std::cmp::Reverse<(u32, u32)>>();
        delta += vec_push_delta(
            &mut self.clauses,
            Stored {
                c,
                sig,
                dead: false,
                done: false,
                sent: None,
                max: None,
                whole_head: false,
                sel: false,
                gbody: false,
                fact,
                from_root,
                x_succ_eq: false,
            },
        );
        self.owned_bytes += delta;
        delta
    }

    /// Adds a clause that is not subsumed, marks dead those it subsumes, and queues it.
    /// The answer is the exact retained bytes it added, or `None` when it was subsumed.
    #[cfg(test)]
    pub fn add(&mut self, c: Clause) -> Option<usize> {
        self.discard_staged_postings(|| true).unwrap();
        let sig = c.sig();
        if self.subsumed(&c, sig) {
            return None;
        }
        Some(self.add_unchecked(c, sig, false, false, false))
    }

    /// Inserts an already constructed clause after admitting the retirement
    /// journal and all retained growth.
    pub fn add_admitted<S: Sink>(&mut self, c: Clause, out: &mut S) -> bool {
        self.insertion_scan(|store, scan| store.add_scanned(c, out, scan))
    }

    fn add_scanned<S: Sink>(&mut self, c: Clause, out: &mut S, scan: &mut Scan) -> bool {
        if !self.clear_staged_postings(scan, out) {
            self.interrupted = true;
            return false;
        }
        let Some(sig) = scan.signature(c.body(), c.head(), out) else {
            self.interrupted = true;
            return false;
        };
        let Some(found) = self.subsumed_with(c.body(), c.head(), sig, &mut |n| scan.read(n, out))
        else {
            self.interrupted = true;
            return false;
        };
        if found {
            return true;
        }
        let Some(mut plan) = RetirementPlan::prepare(self, c.body(), c.head(), sig, scan, out)
        else {
            self.interrupted = true;
            return false;
        };
        let ok = (|| {
            let (anchor, index) = self.index_preflight(c.body(), c.head(), scan, out)?;
            let Some(bound) = index.checked_add(c.literal_heap()) else {
                out.speculative_overflow();
                return None;
            };
            if !out.admit_dl(bound) {
                return None;
            }
            Some(self.stage_and_publish(
                c,
                sig,
                (false, false, None),
                &mut plan,
                anchor,
                bound,
                scan,
                out,
            ))
        })()
        .unwrap_or(false);
        plan.release(out);
        self.interrupted |= !ok;
        ok
    }

    #[allow(clippy::too_many_arguments)]
    fn stage_and_publish<S: Sink>(
        &mut self,
        c: Clause,
        sig: u64,
        provenance: (bool, bool, Option<u32>),
        plan: &mut RetirementPlan,
        anchor: Option<Lit>,
        bound: usize,
        scan: &mut Scan,
        out: &mut S,
    ) -> bool {
        let (fact, from_root, root_id) = provenance;
        let mut postings = 0;
        let mut staged = 0;
        for &l in c.head() {
            if !scan.read(1, out) {
                break;
            }
            postings += self.stage_literal(l);
            staged += 1;
        }
        // Stage the body after the head so a single prefix length suffices
        // to unwind either index on interruption, before this ID is reused.
        if staged == c.head().len() {
            for &l in c.body() {
                if !scan.read(1, out) {
                    break;
                }
                postings += map_vec_push(&mut self.by_body, l, self.clauses.len() as u32);
                staged += 1;
            }
        }
        self.owned_bytes += postings;
        if staged < c.parts().0.len() || !plan.retire(self, scan, out) {
            let mut kept = postings;
            if staged > 0 {
                let bytes = c.literal_heap();
                self.owned_bytes += bytes;
                kept += bytes;
                self.staged_postings = Some((c, staged));
            }
            out.commit_dl(bound, kept);
            return false;
        }
        let delta = postings
            + self.insert(
                c,
                sig,
                fact,
                from_root,
                out.dl().weight_clause_heads,
                anchor,
            );
        let extra = plan.publish(self, bound - delta);
        self.owned_bytes += extra;
        if fact {
            self.clauses.last_mut().unwrap().sent = root_id;
        }
        out.commit_dl(bound, delta + extra);
        out.dl().on_queue_push();
        true
    }

    /// Pre-admits clause construction copy/shrink scratch and store index growth before
    /// building `Clause` from `(body, head)`. When `covered_payload > 0`, the caller already
    /// holds a `Sink::admit_dl` reservation of `covered_payload` covering the source buffer;
    /// returns `(ok, consumed_covered)` where `consumed_covered` is `true` iff `commit_dl`
    /// settled `covered_payload` (so the caller should disarm its guard).
    #[cfg(test)]
    pub fn add_parts_admitted_covered<S: Sink>(
        &mut self,
        body: Vec<Lit>,
        head: Vec<Lit>,
        covered_payload: usize,
        out: &mut S,
    ) -> (bool, bool) {
        self.add_parts_admitted_covered_with_fact(
            body,
            head,
            covered_payload,
            false,
            false,
            None,
            out,
        )
    }

    /// [`Store::add_parts_admitted_covered`], conferring exact root-unit provenance
    /// (`Stored::fact = true`) when `is_fact` is set and the normalized clause is an exact
    /// empty-body unit, and root-clause provenance (`Stored::from_root = true`) when
    /// `is_from_root` is set and the normalized clause is an exact empty-body clause. When a
    /// live exact duplicate already exists in the store (even if still queued), marks its
    /// root provenance flags in place with zero allocation. With `root_id`, the root's table
    /// id of that unit, the stored copy takes the root's id as the id it goes to predecessors
    /// by, in place of any local id it was sent by before, so that every forwarded copy
    /// carries the root's id whatever the arrival order (item 1061).
    #[allow(clippy::too_many_arguments)]
    fn add_parts_admitted_covered_with_fact<S: Sink>(
        &mut self,
        mut body: Vec<Lit>,
        mut head: Vec<Lit>,
        covered_payload: usize,
        is_fact: bool,
        is_from_root: bool,
        root_id: Option<u32>,
        out: &mut S,
    ) -> (bool, bool) {
        self.insertion_scan(|store, scan| {
            if !scan.normalize(&mut body, out) || !scan.normalize(&mut head, out) {
                store.interrupted = true;
                return (false, false);
            }
            store.add_sorted_parts_scanned(
                body,
                head,
                covered_payload,
                (is_fact, is_from_root, root_id),
                out,
                scan,
            )
        })
    }

    /// Inserts parts that the rule has already sorted and deduplicated.
    pub(super) fn add_sorted_parts_admitted<S: Sink>(
        &mut self,
        body: Vec<Lit>,
        head: Vec<Lit>,
        covered_payload: usize,
        provenance: (bool, bool, Option<u32>),
        out: &mut S,
    ) -> (bool, bool) {
        self.insertion_scan(|store, scan| {
            store.add_sorted_parts_scanned(body, head, covered_payload, provenance, out, scan)
        })
    }

    fn add_sorted_parts_scanned<S: Sink>(
        &mut self,
        body: Vec<Lit>,
        head: Vec<Lit>,
        covered_payload: usize,
        provenance: (bool, bool, Option<u32>),
        out: &mut S,
        scan: &mut Scan,
    ) -> (bool, bool) {
        if !self.clear_staged_postings(scan, out) {
            self.interrupted = true;
            return (false, false);
        }
        let (is_fact, is_from_root, root_id) = provenance;
        let unit_fact = is_fact && body.is_empty() && head.len() == 1;
        let from_root = (is_from_root || unit_fact) && body.is_empty() && !head.is_empty();
        let Some(sig) = scan.signature(&body, &head, out) else {
            self.interrupted = true;
            return (false, false);
        };
        if unit_fact || from_root {
            let Some(found) =
                self.subsumer_empty_body_metered(&head, sig, &mut |n| scan.read(n, out))
            else {
                self.interrupted = true;
                return (false, false);
            };
            if let Some(id) = found {
                let s = &mut self.clauses[id as usize];
                // `subsumer_empty_body_metered` already proved `s.c.body().is_empty()` and
                // `s.c.head()` is a subset of normalized `head`, so equal lengths imply an
                // exact match in O(1) without a second pass over `head`.
                if s.c.body().is_empty() && s.c.head().len() == head.len() {
                    if from_root {
                        s.from_root = true;
                    }
                    if unit_fact {
                        s.fact = true;
                        if root_id.is_some() {
                            s.sent = root_id;
                        }
                    }
                }
                return (true, false);
            }
        } else {
            match self.subsumed_with(&body, &head, sig, &mut |n| scan.read(n, out)) {
                Some(true) => return (true, false),
                None => {
                    self.interrupted = true;
                    return (false, false);
                }
                Some(false) => {}
            }
        }
        let Some(mut plan) = RetirementPlan::prepare(self, &body, &head, sig, scan, out) else {
            self.interrupted = true;
            return (false, false);
        };
        let Some((anchor, index_bound)) = self.index_preflight(&body, &head, scan, out) else {
            plan.release(out);
            self.interrupted = true;
            return (false, false);
        };
        let Some((total_need, extra_need)) = (|| {
            let payload = body
                .len()
                .checked_add(head.len())?
                .checked_mul(std::mem::size_of::<Lit>())?;
            let build_alloc = Clause::build_alloc_bound(&body, &head)?;
            let during_build = covered_payload.checked_add(build_alloc)?;
            let during_index = payload.checked_add(index_bound)?;
            let total = during_build.max(during_index);
            let extra = total.saturating_sub(covered_payload);
            Some((total, extra))
        })() else {
            out.speculative_overflow();
            plan.release(out);
            self.interrupted = true;
            return (false, false);
        };
        if extra_need > 0 && !out.admit_dl(extra_need) {
            plan.release(out);
            self.interrupted = true;
            return (false, false);
        }
        if extra_need == 0 && out.stopped() {
            plan.release(out);
            self.interrupted = true;
            return (false, false);
        }
        let c = Clause::from_sorted(body, head);
        let bound = covered_payload + extra_need;
        debug_assert!(bound >= total_need);
        let ok = self.stage_and_publish(
            c,
            sig,
            (unit_fact, from_root, root_id),
            &mut plan,
            anchor,
            bound,
            scan,
            out,
        );
        plan.release(out);
        self.interrupted |= !ok;
        (ok, true)
    }

    /// Pre-admits clause construction and store index growth before building `Clause` from
    /// `(body, head)`. Returns `false` and marks `interrupted` without copying or mutating
    /// `self` when `out` refuses the growth.
    pub fn add_parts_admitted<S: Sink>(
        &mut self,
        body: Vec<Lit>,
        head: Vec<Lit>,
        out: &mut S,
    ) -> bool {
        self.add_parts_admitted_covered_with_fact(body, head, 0, false, false, None, out)
            .0
    }

    /// [`Store::add_parts_admitted`], with exact root-unit provenance when `is_fact` is set,
    /// root-clause provenance when `is_from_root` is set, and the root's table id `root_id`
    /// of the unit when the run forwards root units, as
    /// [`Store::add_parts_admitted_covered_with_fact`] describes.
    #[cfg(test)]
    pub fn add_parts_admitted_with_fact<S: Sink>(
        &mut self,
        body: Vec<Lit>,
        head: Vec<Lit>,
        is_fact: bool,
        is_from_root: bool,
        root_id: Option<u32>,
        out: &mut S,
    ) -> bool {
        self.add_parts_admitted_covered_with_fact(
            body,
            head,
            0,
            is_fact,
            is_from_root,
            root_id,
            out,
        )
        .0
    }

    /// Whether processed clause `id` with maximal literals `max` joins the Pred list of a
    /// run without the root. Admission and insertion both use it, so a clause that stays in
    /// its context, such as one whose head holds `x ≉ y`, asks for no Pred growth.
    fn pred_listed(&self, rooted: Option<&Rooted>, id: u32, max: &[Lit], lits: &Lits) -> bool {
        max.is_empty() && rooted.is_none() && self.clauses[id as usize].c.unrooted_pred_ready(lits)
    }

    /// Upper bound on peak allocation needed to index processed clause `id` with maximal
    /// literals `max`, where `listed` says whether it joins the Pred list.
    fn next_growth_bound(
        &self,
        ix: &Index,
        rooted: Option<&Rooted>,
        id: u32,
        max: &[Lit],
        listed: bool,
    ) -> Option<usize> {
        let mut bound = 0usize;
        if listed {
            bound = bound.checked_add(vec_grow_bound(&self.preds)?)?;
        }
        if max.len() > 1 && max != self.clauses[id as usize].c.head() {
            bound = bound.checked_add(Maxima::growth(self.multi.as_deref(), max.len())?)?;
        }
        let new_vec =
            next_vec_cap(0, std::mem::size_of::<u32>())?.checked_mul(std::mem::size_of::<u32>())?;
        let (mut nx, mut nxl, mut nf, mut nsucc, mut nrl) = (0usize, 0, 0, 0, 0);
        for &l in max {
            match l.kind() {
                X => {
                    if let Some(v) = self.by_x.get(&l.atom()) {
                        bound = bound.checked_add(vec_grow_bound(v)?)?;
                    } else {
                        nx += 1;
                        bound = bound.checked_add(new_vec)?;
                    }
                }
                XL => {
                    if let Some(v) = self.by_xl.get(&l) {
                        bound = bound.checked_add(vec_grow_bound(v)?)?;
                    } else {
                        nxl += 1;
                        bound = bound.checked_add(new_vec)?;
                    }
                }
                RL => {
                    if let Some(v) = self.by_f.get(&l.fun()) {
                        bound = bound.checked_add(vec_grow_bound(v)?)?;
                    } else {
                        nf += 1;
                        bound = bound.checked_add(new_vec)?;
                    }
                    if let Some(v) = self.by_succ.get(&l) {
                        bound = bound.checked_add(vec_grow_bound(v)?)?;
                    } else {
                        nsucc += 1;
                        bound = bound.checked_add(new_vec)?;
                    }
                    if let Some(v) = self.by_rl.get(&l.atom()) {
                        bound = bound.checked_add(vec_grow_bound(v)?)?;
                    } else {
                        nrl += 1;
                        bound = bound.checked_add(new_vec)?;
                    }
                }
                _ => {
                    if let Some(v) = self.by_f.get(&l.fun()) {
                        bound = bound.checked_add(vec_grow_bound(v)?)?;
                    } else {
                        nf += 1;
                        bound = bound.checked_add(new_vec)?;
                    }
                    if let Some(v) = self.by_succ.get(&l) {
                        bound = bound.checked_add(vec_grow_bound(v)?)?;
                    } else {
                        nsucc += 1;
                        bound = bound.checked_add(new_vec)?;
                    }
                }
            }
        }
        bound = bound.checked_add(hash_table_grow_bound(
            self.by_x.len(),
            self.by_x.capacity(),
            nx,
            std::mem::size_of::<(Ex, Vec<u32>)>(),
        )?)?;
        bound = bound.checked_add(hash_table_grow_bound(
            self.by_xl.len(),
            self.by_xl.capacity(),
            nxl,
            std::mem::size_of::<(Lit, Vec<u32>)>(),
        )?)?;
        bound = bound.checked_add(hash_table_grow_bound(
            self.by_f.len(),
            self.by_f.capacity(),
            nf,
            std::mem::size_of::<(Ex, Vec<u32>)>(),
        )?)?;
        bound = bound.checked_add(hash_table_grow_bound(
            self.by_succ.len(),
            self.by_succ.capacity(),
            nsucc,
            std::mem::size_of::<(Lit, Vec<u32>)>(),
        )?)?;
        bound = bound.checked_add(hash_table_grow_bound(
            self.by_rl.len(),
            self.by_rl.capacity(),
            nrl,
            std::mem::size_of::<(u32, Vec<u32>)>(),
        )?)?;
        if let Some(o) = rooted {
            let terms_bound = match self.terms.as_deref() {
                Some(t) => t.index_all_bound(o, max)?,
                None => std::mem::size_of::<ByTerm>()
                    .checked_add(ByTerm::fresh_index_all_bound(o, max)?)?,
            };
            bound = bound.checked_add(terms_bound)?;
            let c = &self.clauses[id as usize].c;
            if Self::indexes_body_guards(c) {
                let guards = self.terms.as_deref().map(|t| &t.guards);
                let mut missing = 0usize;
                let posting = std::mem::size_of::<GuardPosting>();
                let new_list = next_vec_cap(0, posting)?.checked_mul(posting)?;
                for (u, _) in Self::guard_endpoints(c, o) {
                    if let Some(list) = guards.and_then(|m| m.get(&u)) {
                        bound = bound.checked_add(vec_grow_bound(list)?)?;
                    } else {
                        missing += 1;
                        bound = bound.checked_add(new_list)?;
                    }
                }
                bound = bound.checked_add(hash_table_grow_bound(
                    guards.map_or(0, |m| m.len()),
                    guards.map_or(0, |m| m.capacity()),
                    missing,
                    std::mem::size_of::<(u32, Vec<GuardPosting>)>(),
                )?)?;
            }
            let mut ng = 0usize;
            for &l in self.clauses[id as usize].c.body() {
                if l.kind() == XL && o.view(l).is_ground() {
                    if let Some(v) = self.by_ground.get(&l) {
                        bound = bound.checked_add(vec_grow_bound(v)?)?;
                    } else {
                        ng += 1;
                        bound = bound.checked_add(new_vec)?;
                    }
                }
            }
            bound = bound.checked_add(hash_table_grow_bound(
                self.by_ground.len(),
                self.by_ground.capacity(),
                ng,
                std::mem::size_of::<(Lit, Vec<u32>)>(),
            )?)?;
        }
        if let Some(&l) = max.iter().find(|l| l.kind() == F)
            && !ix.disjoint_of(ix.head(l.atom())).is_empty()
        {
            bound = bound.checked_add(map_vec_push_bound(&self.by_cert, &l.fun())?)?;
        }
        Some(bound)
    }

    fn indexes_body_guards(c: &Clause) -> bool {
        !c.body().is_empty() && super::dl_rules::select_ground() && !super::dl_root::is_marker(c)
    }

    fn guard_endpoints<'a>(c: &'a Clause, o: &'a Rooted) -> impl Iterator<Item = (u32, Lit)> + 'a {
        c.body().iter().filter(|l| l.kind() == XL).flat_map(|&l| {
            o.view(l)
                .guard_constants()
                .into_iter()
                .flatten()
                .map(move |u| (u, l))
        })
    }

    /// Marks clause `id` processed and updates every processing index, returning exact
    /// retained byte growth.
    fn index_processed(
        &mut self,
        ix: &Index,
        rooted: Option<&Rooted>,
        id: u32,
        max: &[Lit],
        pred_ok: bool,
    ) -> usize {
        let mut delta = 0usize;
        {
            let s = &mut self.clauses[id as usize];
            s.done = true;
            s.max = max.first().copied();
        }
        // a rooted run lists the clauses over the predecessor by its own test
        if max.is_empty() && rooted.is_none() && pred_ok {
            delta += vec_push_delta(&mut self.preds, id);
        }
        if max.len() > 1 {
            let stored = &mut self.clauses[id as usize];
            if max == stored.c.head() {
                stored.whole_head = true;
            } else {
                let before = self.multi.as_deref().map_or(0, Maxima::bytes);
                let m = self.multi.get_or_insert_with(Box::default);
                m.append(id, max);
                delta += m.bytes() - before;
            }
        }
        for &l in max {
            match l.kind() {
                X => delta += map_vec_push(&mut self.by_x, l.atom(), id),
                XL => delta += map_vec_push(&mut self.by_xl, l, id),
                RL => {
                    delta += map_vec_push(&mut self.by_f, l.fun(), id);
                    delta += map_vec_push(&mut self.by_succ, l, id);
                    delta += map_vec_push(&mut self.by_rl, l.atom(), id);
                }
                _ => {
                    delta += map_vec_push(&mut self.by_f, l.fun(), id);
                    delta += map_vec_push(&mut self.by_succ, l, id);
                }
            }
        }
        if let Some(o) = rooted {
            let fresh = self.terms.is_none();
            let t = self.terms.get_or_insert_with(Box::default);
            if fresh {
                delta += std::mem::size_of::<ByTerm>();
            }
            let mut x_succ = false;
            for &l in max {
                let v = o.view(l);
                x_succ |= ByTerm::x_succ(v);
                delta += t.index(v, id);
            }
            if x_succ {
                t.x_succ_eqs += 1;
                self.clauses[id as usize].x_succ_eq = true;
            }
            let c = &self.clauses[id as usize].c;
            if Self::indexes_body_guards(c) {
                for (u, guard) in Self::guard_endpoints(c, o) {
                    if t.guards
                        .get(&u)
                        .and_then(|v| v.last())
                        .is_none_or(|p| p.clause != id)
                    {
                        let growth = map_vec_push(
                            &mut t.guards,
                            u,
                            GuardPosting {
                                clause: id,
                                first_xid: guard.xid(),
                            },
                        );
                        t.owned_bytes += growth;
                        delta += growth;
                    }
                }
            }
            for &l in self.clauses[id as usize].c.body() {
                if l.kind() == XL && o.view(l).is_ground() {
                    delta += map_vec_push(&mut self.by_ground, l, id);
                }
            }
        }
        if let Some(l) = self.max_of(id, |l| l.kind() == F)
            && !ix.disjoint_of(ix.head(l.atom())).is_empty()
        {
            delta += map_vec_push(&mut self.by_cert, l.fun(), id);
        }
        self.owned_bytes += delta;
        delta
    }

    /// The next clause to process, which is marked processed and indexed by its maximal
    /// literals, under the order of a rooted run when `rooted` is given.
    #[cfg(test)]
    pub fn next(&mut self, ix: &Index, rooted: Option<&Rooted>, max: &mut Vec<Lit>) -> Option<u32> {
        while let Some(std::cmp::Reverse((_, id))) = self.queue.pop() {
            let s = &self.clauses[id as usize];
            if self.is_dead(id as usize) {
                continue;
            }
            match rooted {
                None => s.c.maximal(ix, max),
                Some(o) => s.c.maximal_rooted(o, max),
            }
            let delta = self.index_processed(ix, rooted, id, max, true);
            self.grown += delta;
            return Some(id);
        }
        None
    }

    /// Peeks the next live queued clause id without popping it. Discards already-subsumed
    /// dead queue entries in place; dead-entry cleanup allocates nothing, updates `dl`'s
    /// resident queue occupancy counter (without crediting retained heap capacity), and leaves
    /// `owned_bytes`, every live clause, and every index unchanged, including if a following
    /// admission refuses.
    pub fn peek_live(&mut self, dl: &super::dl_rules::DlRun) -> Option<u32> {
        let mut dead_popped = 0usize;
        let live = loop {
            let Some(&std::cmp::Reverse((_, id))) = self.queue.peek() else {
                break None;
            };
            if self.is_dead(id as usize) {
                self.queue.pop();
                dead_popped += 1;
                continue;
            }
            break Some(id);
        };
        if dead_popped > 0 {
            dl.on_queue_pop(dead_popped);
        }
        live
    }

    /// Upper bound on additional temporary scratch `(views_bytes, max_peak_add)` needed above
    /// `max`'s current capacity to compute the maximal literals of clause `id` into `max`.
    /// In a rooted run `maximal_rooted` can allocate a `Vec<XLit>` of views and can grow `max`
    /// up to `head.len()`. The final reallocation holds consecutive capacities simultaneously
    /// under the old/new overlap model.
    pub fn next_scratch_bound(
        &self,
        id: u32,
        rooted: bool,
        max: &[Lit],
        max_cap: usize,
    ) -> Option<(usize, usize)> {
        let _ = max;
        let head_len = self.clauses[id as usize].c.head().len();
        let views = if rooted {
            head_len.checked_mul(std::mem::size_of::<XLit>())?
        } else {
            0
        };
        let target_len = if rooted {
            head_len
        } else {
            usize::from(head_len > 0)
        };
        let max_peak_add = if target_len <= max_cap {
            0
        } else {
            let mut prev = max_cap;
            let mut cap = max_cap;
            while cap < target_len {
                prev = cap;
                cap = next_vec_cap(cap, std::mem::size_of::<Lit>())?;
            }
            // Peak `max` storage during the final growth is `(prev + cap)` entries; callers
            // already hold `max_cap` entries, so the additional peak above `max_cap` is
            // `(prev - max_cap) + cap`.
            prev.checked_sub(max_cap)?
                .checked_add(cap)?
                .checked_mul(std::mem::size_of::<Lit>())?
        };
        Some((views, max_peak_add))
    }

    /// Computes the maximal literals of live queued clause `id` into `max` and returns the
    /// index-growth bound (`None` on overflow) without popping or mutating processing indexes.
    /// It records whether the clause joins the Pred list, which [`Store::next_commit`] takes.
    pub fn next_prepare_id(
        &mut self,
        ix: &Index,
        rooted: Option<&Rooted>,
        id: u32,
        max: &mut Vec<Lit>,
        lits: &Lits,
    ) -> Option<usize> {
        match rooted {
            None => self.clauses[id as usize].c.maximal(ix, max),
            Some(o) => self.clauses[id as usize].c.maximal_rooted(o, max),
        }
        let listed = self.pred_listed(rooted, id, max, lits);
        self.prepared = Some((id, listed));
        self.next_growth_bound(ix, rooted, id, max, listed)
    }

    /// A previous Factor step may have left a ≠ b beside the hidden pivot s = b.
    /// Make that inequality available to Eq first. Its discharge exposes the
    /// remaining alternatives, with every residue of the equality premise intact.
    fn add_stage_pivot(order: &Rooted<'_>, c: &Clause, eq: Lit, b: u32, max: &mut Vec<Lit>) {
        if max.contains(&eq) {
            return;
        }
        max.push(eq);
        if let Some(residue) = order.factor_residue(c.head(), b)
            && !max.contains(&residue)
        {
            max.push(residue);
        }
    }

    /// Select the additional empty-body Eq and Factor pivots of the query or root.
    /// The ordinary maxima still drive all the inferences that used them before.
    pub fn next_prepare_stage_id(
        &mut self,
        order: &Rooted<'_>,
        query: bool,
        id: u32,
        max: &mut Vec<Lit>,
    ) -> Option<usize> {
        let c = &self.clauses[id as usize].c;
        c.maximal_rooted(order, max);
        if (super::dl_rules::select_ground() || super::dl_rules::ground_body_cut())
            && c.body().is_empty()
            && max.len() < c.head().len()
        {
            if query {
                let mut greatest = None;
                let mut pair = false;
                let mut ground = false;
                let mut predicates_only = true;
                let mut local = false;
                let first_aux = super::dl_rules::dix(order.ix)
                    .nom
                    .as_ref()
                    .map_or(u32::MAX, |nom| nom.first());
                for &lit in c.head() {
                    match order.view(lit) {
                        XLit::Eq(RTerm::X, RTerm::C(u)) => {
                            pair |= greatest.is_some();
                            greatest = greatest.max(Some((u, lit)));
                        }
                        p @ (XLit::Atom(..) | XLit::Role(..)) if p.is_ground() => ground = true,
                        XLit::Atom(a, RTerm::X) if rank(order.ix, a).0 == 2 => local = true,
                        _ => predicates_only = false,
                    }
                }
                // Factor uses the greatest alternative even under a foreign
                // residue. A single equality also rewrites named query atoms
                // when a ground predicate hides it beside query-class atoms.
                // Nom can introduce an entire family of auxiliary constants. Keep
                // the original ground-predicate case for those alternatives.
                if let Some((u, eq)) = greatest
                    && ((ground && predicates_only && !local)
                        || u < first_aux && (pair || ground && predicates_only))
                {
                    Self::add_stage_pivot(order, c, eq, u, max);
                }
            }
            for &lit in c.head() {
                if lit.kind() != XL || max.contains(&lit) {
                    continue;
                }
                let XLit::Eq(RTerm::C(b), f @ RTerm::Fc(..)) = order.view(lit) else {
                    continue;
                };
                // Factor on the greatest constant for this successor, even when
                // a residue on an unrelated successor is above the pair.
                let mut has_lower = false;
                let mut has_higher = false;
                for &other in c.head() {
                    if other.kind() == XL
                        && let XLit::Eq(RTerm::C(a), t) = order.view(other)
                        && t == f
                    {
                        has_lower |= a < b;
                        has_higher |= a > b;
                    }
                }
                if has_lower && !has_higher {
                    Self::add_stage_pivot(order, c, lit, b, max);
                }
            }
        }
        // Rooted Pred registrations are decided by the whole-clause test in process.
        self.prepared = Some((id, false));
        self.next_growth_bound(order.ix, Some(order), id, max, false)
    }

    /// Pops and indexes the clause prepared by [`Store::next_prepare_id`], returning the
    /// exact retained byte delta.
    pub fn next_commit(
        &mut self,
        ix: &Index,
        rooted: Option<&Rooted>,
        id: u32,
        max: &[Lit],
        dl: &super::dl_rules::DlRun,
    ) -> usize {
        let popped = self.queue.pop();
        debug_assert_eq!(popped.map(|r| r.0.1), Some(id));
        if popped.is_some() {
            dl.on_queue_pop(1);
        }
        let listed = match self.prepared.take() {
            Some((p, listed)) if p == id => listed,
            _ => self.pred_listed(rooted, id, max, &dl.lits),
        };
        self.index_processed(ix, rooted, id, max, listed)
    }

    /// Whether the processing queue still holds at least one entry.
    #[cfg(test)]
    pub fn has_queued(&self) -> bool {
        !self.queue.is_empty()
    }

    /// [`Store::next`], pre-admitting maximal-literal scratch and peak index growth against
    /// `out` before computing maxima or popping/mutating any processing index. Leaves the
    /// live clause queued and marks `interrupted` on refusal (already-subsumed dead queue
    /// entries ahead of it may be discarded without allocating).
    #[cfg(test)]
    pub fn next_admitted<S: Sink>(
        &mut self,
        ix: &Index,
        rooted: Option<&Rooted>,
        max: &mut Vec<Lit>,
        out: &mut S,
    ) -> Option<u32> {
        let id = self.peek_live(out.dl())?;
        let max_cap_before = max.capacity();
        let Some((views_bytes, max_peak_add)) =
            self.next_scratch_bound(id, rooted.is_some(), max, max_cap_before)
        else {
            out.speculative_overflow();
            self.interrupted = true;
            return None;
        };
        let Some(scratch) = views_bytes.checked_add(max_peak_add) else {
            out.speculative_overflow();
            self.interrupted = true;
            return None;
        };
        let mut scratch_guard = super::saturate::Guard::new(out);
        if scratch > 0 && !scratch_guard.admit_add(scratch) {
            self.interrupted = true;
            return None;
        }
        let Some(bound) = self.next_prepare_id(ix, rooted, id, max, &scratch_guard.dl().lits)
        else {
            scratch_guard.speculative_overflow();
            self.interrupted = true;
            return None;
        };
        // `views` dropped inside `maximal_rooted`; keep only net `max` growth while admitting.
        let max_growth = max.capacity().saturating_sub(max_cap_before) * std::mem::size_of::<Lit>();
        scratch_guard.release_to(max_growth);
        if !scratch_guard.admit_dl(bound) {
            self.interrupted = true;
            return None;
        }
        let delta = self.next_commit(ix, rooted, id, max, scratch_guard.dl());
        scratch_guard.commit_dl(bound, delta);
        Some(id)
    }

    /// Appends `id` to `self.preds`, pre-admitting vector growth against `out`.
    pub fn push_pred_admitted<S: Sink>(&mut self, id: u32, out: &mut S) -> bool {
        let Some(bound) = vec_grow_bound(&self.preds) else {
            out.speculative_overflow();
            self.interrupted = true;
            return false;
        };
        if !out.admit_dl(bound) {
            self.interrupted = true;
            return false;
        }
        let delta = vec_push_delta(&mut self.preds, id);
        self.owned_bytes += delta;
        out.commit_dl(bound, delta);
        true
    }

    /// Marks every clause with `l` in its head dead in place, without allocating.
    pub fn kill_head(&mut self, l: Lit) {
        if let Some(ids) = self.by_lit.get(&l) {
            for &i in Self::published_ids(ids, self.clauses.len()) {
                if !self.is_dead(i as usize) {
                    let s = &mut self.clauses[i as usize];
                    s.dead = true;
                    retire_x_succ(s, self.terms.as_deref_mut());
                    hint_dead(
                        &mut self.by_last,
                        &mut self.by_anchor,
                        &mut self.empty,
                        s.c.body(),
                        s.c.head(),
                        i,
                    );
                }
            }
        }
    }

    /// Whether any live clause `D` in this store contains one of `blockers` in its head
    /// and subsumes the weakened witness conclusion
    /// `body → (head \ {resolved}) ∨ witness ∨ ⋁ blockers` (item 896, R1a).
    ///
    /// Every inspected setup literal, blocker-key probe, and `by_lit` entry (including dead
    /// and signature-rejected clauses) increments `*reads`, and `keep_going` is invoked
    /// every `chunk` reads so the caller can charge scan work with remainder carry and
    /// respect cancellation or work bounds.
    #[allow(clippy::too_many_arguments)]
    pub fn has_clause_blocker(
        &self,
        body: &[Lit],
        head: &[Lit],
        resolved: Lit,
        witness: Lit,
        blockers: &[Ex],
        chunk: usize,
        reads: &mut usize,
        mut keep_going: impl FnMut(&mut usize) -> bool,
    ) -> bool {
        if self.by_last.is_empty() || blockers.is_empty() {
            return false;
        }
        let chunk = chunk.max(1);
        let mut allowed_sig = witness.sig_bit();
        for &l in body {
            *reads += 1;
            if *reads >= chunk && !keep_going(reads) {
                return false;
            }
            allowed_sig |= l.sig_bit();
        }
        for &l in head {
            *reads += 1;
            if *reads >= chunk && !keep_going(reads) {
                return false;
            }
            if l != resolved {
                allowed_sig |= l.sig_bit();
            }
        }
        for &g in blockers {
            *reads += 1;
            if *reads >= chunk && !keep_going(reads) {
                return false;
            }
            allowed_sig |= Lit::x(g).sig_bit();
        }
        for &g in blockers {
            *reads += 1;
            if *reads >= chunk && !keep_going(reads) {
                return false;
            }
            let Some(ids) = self.by_lit.get(&Lit::x(g)) else {
                continue;
            };
            for &i in Self::published_ids(ids, self.clauses.len()) {
                *reads += 1;
                if *reads >= chunk && !keep_going(reads) {
                    return false;
                }
                let s = &self.clauses[i as usize];
                if self.is_dead(i as usize) || (s.sig & !allowed_sig) != 0 {
                    continue;
                }
                if !subset(s.c.body(), body) {
                    continue;
                }
                if s.c.head().iter().all(|&m| {
                    m == witness
                        || (m != resolved && head.binary_search(&m).is_ok())
                        || (m.kind() == X && blockers.binary_search(&m.atom()).is_ok())
                }) {
                    return true;
                }
            }
        }
        false
    }

    /// Indexes a processed clause by its maximal literal over a successor term, and adds
    /// what the table and the list grew by to the bytes the run's estimate has not seen,
    /// since a store can hold as many keys as clauses.
    #[cfg(test)]
    fn index_succ(&mut self, l: Lit, id: u32) {
        let delta = map_vec_push(&mut self.by_succ, l, id);
        self.owned_bytes += delta;
        self.grown += delta;
    }

    fn multiple(&self, i: u32) -> Option<&[Lit]> {
        let stored = &self.clauses[i as usize];
        if stored.whole_head {
            return Some(stored.c.head());
        }
        let m = self.multi.as_deref()?;
        Some(&m.lits[m.ranges.get(&i)?.clone()])
    }

    /// The maximal literals of a processed clause.
    pub fn maxima(&self, i: u32) -> &[Lit] {
        self.multiple(i)
            .unwrap_or_else(|| self.clauses[i as usize].max.as_slice())
    }

    /// Every maximal literal of the processed clause in selection order.
    pub fn maxes(&self, i: u32) -> impl Iterator<Item = Lit> + '_ {
        self.maxima(i).iter().copied()
    }

    pub fn max_of(&self, i: u32, p: impl Fn(Lit) -> bool) -> Option<Lit> {
        match self.clauses[i as usize].max {
            Some(l) if p(l) => Some(l),
            _ => self.multiple(i)?.iter().copied().find(|&l| p(l)),
        }
    }

    /// Like [`Store::max_of`], billing each scanned maximal literal in `multi` to `read`.
    /// Returns `None` if `read` stops the scan, otherwise `Some(found)`.
    #[inline]
    pub fn max_of_metered(
        &self,
        i: u32,
        mut read: impl FnMut(usize) -> bool,
        p: impl Fn(Lit) -> bool,
    ) -> Option<Option<Lit>> {
        match self.clauses[i as usize].max {
            Some(l) if p(l) => Some(Some(l)),
            _ => {
                let Some(ms) = self.multiple(i) else {
                    return Some(None);
                };
                for &l in ms.iter() {
                    if !read(1) {
                        return None;
                    }
                    if p(l) {
                        return Some(Some(l));
                    }
                }
                Some(None)
            }
        }
    }

    /// The bytes processing added to the indexes since the last call, for the run's
    /// estimate.
    #[cfg(test)]
    pub fn take_grown(&mut self) -> usize {
        std::mem::take(&mut self.grown)
    }

    /// The processed clauses that are not dead whose maximal literals include `X(a)`.
    pub fn with_x(&self, a: Ex) -> impl Iterator<Item = u32> + '_ {
        self.by_x
            .get(&a)
            .into_iter()
            .flatten()
            .copied()
            .filter(|&i| !self.is_dead(i as usize))
    }

    /// The processed clauses that are not dead whose maximal literal is over `f_e(x)`.
    pub fn with_succ_fun(&self, e: Ex) -> impl Iterator<Item = u32> + '_ {
        self.by_f
            .get(&e)
            .into_iter()
            .flatten()
            .copied()
            .filter(|&i| !self.is_dead(i as usize))
    }

    /// The processed clauses that are not dead whose maximal literal is `l`, over a
    /// successor term.
    pub fn with_succ(&self, l: Lit) -> impl Iterator<Item = u32> + '_ {
        self.by_succ
            .get(&l)
            .into_iter()
            .flatten()
            .copied()
            .filter(move |&i| {
                let s = &self.clauses[i as usize];
                !self.is_dead(i as usize)
                    && (s.max == Some(l) || self.max_of(i, |m| m == l).is_some())
            })
    }

    /// The processed clauses that are not dead whose maximal literal is over `f(x)`, with
    /// that literal.
    pub fn over(&self, f: Ex) -> impl Iterator<Item = (u32, Lit)> + '_ {
        self.by_f
            .get(&f)
            .into_iter()
            .flatten()
            .filter_map(move |&i| {
                (!self.is_dead(i as usize)).then_some(())?;
                self.max_of(i, |l| matches!(l.kind(), F | RL | EQ | NE) && l.fun() == f)
                    .map(|l| (i, l))
            })
    }

    /// Visits each live clause whose maximal literal is `l` over a successor term, billing
    /// every raw posting in `by_succ` and any multi-maxima scan to `read` before filtering.
    /// Returns `true` if traversal completed, `false` if `read` refused or `cb` returned `false`.
    pub fn for_each_with_succ_metered(
        &self,
        l: Lit,
        mut read: impl FnMut(usize) -> bool,
        mut cb: impl FnMut(u32) -> bool,
    ) -> bool {
        let Some(ids) = self.by_succ.get(&l) else {
            return true;
        };
        for &i in ids {
            if !read(1) {
                return false;
            }
            let s = &self.clauses[i as usize];
            if self.is_dead(i as usize) {
                continue;
            }
            let matched = if s.max == Some(l) {
                true
            } else {
                match self.max_of_metered(i, &mut read, |m| m == l) {
                    Some(found) => found.is_some(),
                    None => return false,
                }
            };
            if matched && !cb(i) {
                return false;
            }
        }
        true
    }

    /// Visits each live clause whose maximal literal is over `f(x)`, billing every raw
    /// posting in `by_f` and any multi-maxima scan to `read` before dead or maxima filtering.
    /// Returns `true` if traversal completed, `false` if `read` refused or `cb` returned `false`.
    pub fn for_each_over_metered(
        &self,
        f: Ex,
        mut read: impl FnMut(usize) -> bool,
        mut cb: impl FnMut(u32, Lit) -> bool,
    ) -> bool {
        let Some(ids) = self.by_f.get(&f) else {
            return true;
        };
        for &i in ids {
            if !read(1) {
                return false;
            }
            if self.is_dead(i as usize) {
                continue;
            }
            let found = match self.max_of_metered(i, &mut read, |l| {
                matches!(l.kind(), F | RL | EQ | NE) && l.fun() == f
            }) {
                Some(found) => found,
                None => return false,
            };
            if let Some(l) = found
                && !cb(i, l)
            {
                return false;
            }
        }
        true
    }
}

/// The first eligible body guard of a clause at an endpoint. Ground guards are interned.
#[derive(Clone, Copy)]
pub(super) struct GuardPosting {
    pub clause: u32,
    pub first_xid: u32,
}

/// The processed clauses of a rooted run's store by the terms of their maximal literals,
/// which the Eq rule reads: every clause by each term of a maximal literal, a constant
/// inside `f(u)` included, and the clauses with a maximal equality by each of its terms.
pub struct ByTerm {
    pub any: FxHashMap<RTerm, Vec<u32>>,
    pub eqs: FxHashMap<RTerm, Vec<u32>>,
    /// Nonmarker clauses by body constant. Each clause occurs once with its first
    /// eligible guard at that endpoint, so either arrival order visits the pair once.
    pub(super) guards: FxHashMap<u32, Vec<GuardPosting>>,
    /// The live processed clauses with a maximal equality between x and a successor term
    /// `f(u)` of a constant, the one kind of stored equality over x that Eq can use whatever
    /// the target (item 1521). A clause leaves the count when it dies.
    pub x_succ_eqs: usize,
    owned_bytes: usize,
}

impl Clone for ByTerm {
    fn clone(&self) -> ByTerm {
        let any = self.any.clone();
        let eqs = self.eqs.clone();
        let guards = self.guards.clone();
        let owned_bytes = std::mem::size_of::<ByTerm>()
            + map_vec_bytes(&any)
            + map_vec_bytes(&eqs)
            + map_vec_bytes(&guards);
        ByTerm {
            any,
            eqs,
            guards,
            x_succ_eqs: self.x_succ_eqs,
            owned_bytes,
        }
    }
}

impl Default for ByTerm {
    fn default() -> ByTerm {
        ByTerm {
            any: FxHashMap::default(),
            eqs: FxHashMap::default(),
            guards: FxHashMap::default(),
            x_succ_eqs: 0,
            owned_bytes: std::mem::size_of::<ByTerm>(),
        }
    }
}

impl ByTerm {
    /// Whether `l` is an equality between x and a successor term of a constant.
    fn x_succ(l: XLit) -> bool {
        matches!(
            l,
            XLit::Eq(RTerm::X, RTerm::Fc(..)) | XLit::Eq(RTerm::Fc(..), RTerm::X)
        )
    }

    fn scan_bytes(&self) -> usize {
        std::mem::size_of::<ByTerm>()
            + map_vec_bytes(&self.any)
            + map_vec_bytes(&self.eqs)
            + map_vec_bytes(&self.guards)
    }

    #[cfg(test)]
    pub fn bytes(&self) -> usize {
        self.owned_bytes
    }

    fn index_all_bound(&self, o: &Rooted, max: &[Lit]) -> Option<usize> {
        let new_vec =
            next_vec_cap(0, std::mem::size_of::<u32>())?.checked_mul(std::mem::size_of::<u32>())?;
        let mut bound = 0usize;
        let (mut n_any, mut n_eqs) = (0usize, 0usize);
        for &l in max {
            let v = o.view(l);
            let (ts, n) = terms_of(v);
            for &t in &ts[..n] {
                if let Some(list) = self.any.get(&t) {
                    bound = bound.checked_add(vec_grow_bound(list)?)?;
                } else {
                    n_any += 1;
                    bound = bound.checked_add(new_vec)?;
                }
                if let RTerm::Fc(_, u) = t {
                    let c = RTerm::C(u);
                    if let Some(list) = self.any.get(&c) {
                        bound = bound.checked_add(vec_grow_bound(list)?)?;
                    } else {
                        n_any += 1;
                        bound = bound.checked_add(new_vec)?;
                    }
                }
                if matches!(v, XLit::Eq(..)) {
                    if let Some(list) = self.eqs.get(&t) {
                        bound = bound.checked_add(vec_grow_bound(list)?)?;
                    } else {
                        n_eqs += 1;
                        bound = bound.checked_add(new_vec)?;
                    }
                }
            }
        }
        let entry = std::mem::size_of::<(RTerm, Vec<u32>)>();
        bound = bound.checked_add(hash_table_grow_bound(
            self.any.len(),
            self.any.capacity(),
            n_any,
            entry,
        )?)?;
        bound = bound.checked_add(hash_table_grow_bound(
            self.eqs.len(),
            self.eqs.capacity(),
            n_eqs,
            entry,
        )?)?;
        Some(bound)
    }

    fn fresh_index_all_bound(o: &Rooted, max: &[Lit]) -> Option<usize> {
        let new_vec =
            next_vec_cap(0, std::mem::size_of::<u32>())?.checked_mul(std::mem::size_of::<u32>())?;
        let (mut n_any, mut n_eqs) = (0usize, 0usize);
        for &l in max {
            let v = o.view(l);
            let (ts, n) = terms_of(v);
            for &t in &ts[..n] {
                n_any += 1;
                if matches!(t, RTerm::Fc(..)) {
                    n_any += 1;
                }
                if matches!(v, XLit::Eq(..)) {
                    n_eqs += 1;
                }
            }
        }
        let entry = std::mem::size_of::<(RTerm, Vec<u32>)>();
        let mut bound = n_any.checked_add(n_eqs)?.checked_mul(new_vec)?;
        bound = bound.checked_add(hash_table_grow_bound(0, 0, n_any, entry)?)?;
        bound = bound.checked_add(hash_table_grow_bound(0, 0, n_eqs, entry)?)?;
        Some(bound)
    }

    fn index(&mut self, l: XLit, id: u32) -> usize {
        let mut delta = 0usize;
        let (ts, n) = terms_of(l);
        for &t in &ts[..n] {
            delta += map_vec_push_dedup(&mut self.any, t, id);
            if let RTerm::Fc(_, u) = t {
                delta += map_vec_push_dedup(&mut self.any, RTerm::C(u), id);
            }
            if matches!(l, XLit::Eq(..)) {
                delta += map_vec_push_dedup(&mut self.eqs, t, id);
            }
        }
        self.owned_bytes += delta;
        delta
    }
}

/// Takes a clause that just died out of [`ByTerm::x_succ_eqs`].
fn retire_x_succ(s: &mut Stored, terms: Option<&mut ByTerm>) {
    if s.x_succ_eq
        && let Some(t) = terms
    {
        debug_assert!(t.x_succ_eqs > 0, "item 1521: x ≈ f(u) count underflow");
        t.x_succ_eqs -= 1;
        s.x_succ_eq = false;
    }
}

/// The terms of a literal at its top positions.
pub fn terms_of(l: XLit) -> ([RTerm; 2], usize) {
    match l {
        XLit::Atom(_, a) => ([a, a], 1),
        XLit::Role(_, a, b) | XLit::Eq(a, b) | XLit::Ne(a, b) => ([a, b], 2),
    }
}

/// The order in which the store processes its clauses, least first: the Horn clauses before
/// the others, as Sequoia does (Bate et al. 2018, Section 5.2.2), so that the clauses that
/// simplify others come early, and then the shorter.
fn priority(c: &Clause, weight_heads: bool) -> u32 {
    let horn = c.head().len() <= 1;
    if weight_heads {
        // Process short conclusions before expanding clauses with many alternatives.
        // Horn clauses still come first at equal scores. Only processing order changes.
        let weighted = c.parts().0.len().saturating_add(c.head().len());
        return u32::try_from(weighted)
            .unwrap_or(u32::MAX)
            .saturating_mul(2)
            | u32::from(!horn);
    }
    (!horn as u32) << 16 | c.parts().0.len() as u32
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn partial_maxima_keep_stable_ranges_across_admitted_growth() {
        let mut slab: Option<Box<Maxima>> = None;
        for id in 0..128 {
            let values = [Lit::x(id), Lit::y(id), Lit::ry(id)];
            let peak = Maxima::growth(slab.as_deref(), values.len()).unwrap();
            let old = slab.as_deref().map_or(0, Maxima::bytes);
            let m = slab.get_or_insert_with(Box::default);
            m.append(id, &values);
            assert!(m.bytes() - old <= peak);
            for j in 0..=id {
                assert_eq!(
                    m.lits[m.ranges[&j].clone()],
                    [Lit::x(j), Lit::y(j), Lit::ry(j)]
                );
            }
        }
        assert!(Maxima::growth(slab.as_deref(), usize::MAX).is_none());
    }

    #[test]
    fn short_clauses_live_in_the_store_slot() {
        assert_eq!(size_of::<Clause>(), 24);
        for n in 0..=4 {
            let lits: Vec<_> = (1..=n).map(Lit::x).collect();
            for split in 0..=lits.len() {
                let c = Clause::new(lits[..split].to_vec(), lits[split..].to_vec());
                assert_eq!(c.body(), &lits[..split]);
                assert_eq!(c.head(), &lits[split..]);
                assert_eq!(
                    c.literal_heap(),
                    if n <= 2 {
                        0
                    } else {
                        size_of_val(lits.as_slice())
                    }
                );
                assert_eq!(c.clone(), c);
            }
        }
    }

    #[test]
    fn subsumption_reads_body_and_head() {
        let a = Clause::new(vec![Lit::x(5)], vec![Lit::x(7)]);
        let b = Clause::new(vec![Lit::x(5), Lit::x(6)], vec![Lit::x(7), Lit::y(8)]);
        assert!(a.subsumes(&b));
        assert!(!b.subsumes(&a));
    }

    #[test]
    fn the_store_drops_what_it_subsumes() {
        let mut s = Store::default();
        assert!(
            s.add(Clause::new(vec![], vec![Lit::x(3), Lit::x(4)]))
                .is_some()
        );
        assert!(
            s.add(Clause::new(vec![], vec![Lit::x(3), Lit::x(4), Lit::x(9)]))
                .is_none()
        );
        assert!(s.add(Clause::new(vec![], vec![Lit::x(3)])).is_some());
        assert!(s.is_dead(0));
    }

    /// A clause from `bits`, over a small alphabet of literals of every kind that a body
    /// or a head holds, so that random clauses meet.
    fn small_clause(rng: &mut u64, body_max: usize, head_max: usize) -> Clause {
        let mut next = || {
            *rng ^= *rng << 13;
            *rng ^= *rng >> 7;
            *rng ^= *rng << 17;
            *rng
        };
        let alphabet = [
            Lit::x(1),
            Lit::x(2),
            Lit::x(3),
            Lit::x(4),
            Lit::y(1),
            Lit::y(2),
            Lit::ry(5),
            Lit::f(7, 1),
        ];
        let mut pick = |max: usize| {
            let n = (next() as usize) % (max + 1);
            let mut v: Vec<Lit> = (0..n)
                .map(|_| alphabet[(next() as usize) % alphabet.len()])
                .collect();
            v.sort_unstable();
            v.dedup();
            v
        };
        let body = pick(body_max);
        let head = pick(head_max);
        Clause::new(body, head)
    }

    #[test]
    fn a_conditional_contradiction_subsumes_only_through_its_body() {
        with_anchor_contradictions(true, || {
            let mut s = Store::default();
            assert!(s.add(Clause::new(vec![Lit::x(1)], vec![])).is_some());
            assert_eq!(s.anchored(), 1);
            assert!(s.empty.is_empty());
            // polarity: the anchor in a head does not satisfy the body
            let unit = Clause::new(vec![], vec![Lit::x(1)]);
            assert!(!s.subsumed(&unit, unit.sig()));
            assert!(!s.subsumed_by_scan(unit.body(), unit.head(), unit.sig()));
            let cond = Clause::new(vec![Lit::x(1), Lit::x(2)], vec![Lit::x(3)]);
            let ((), seen) = anchor_probe::observe(true, || {
                assert!(s.subsumed(&cond, cond.sig()));
            });
            assert_eq!(seen.anchored_hits, 1);
            assert_eq!(seen.checked, 1);
            // a clause with an empty body reads no bucket
            let ((), seen) = anchor_probe::observe(true, || {
                assert!(!s.subsumed(&unit, unit.sig()));
            });
            assert_eq!(seen.read, 0);
            // a dead anchored clause no longer subsumes
            s.clauses[0].dead = true;
            assert!(!s.subsumed(&cond, cond.sig()));
            assert!(!s.subsumed_by_scan(cond.body(), cond.head(), cond.sig()));
            // the empty clause subsumes everything from the list
            assert!(s.add(Clause::new(vec![], vec![])).is_some());
            assert_eq!(s.empty.iter().map(|c| c.id).collect::<Vec<_>>(), vec![1]);
            assert!(s.subsumed(&unit, unit.sig()));
            assert!(s.subsumed(&cond, cond.sig()));
            s.check_anchor_layout();
        });
    }

    #[test]
    fn the_anchor_is_the_least_held_body_literal_and_the_greatest_on_ties() {
        with_anchor_contradictions(true, || {
            let mut s = Store::default();
            let (a, b, c) = (Lit::x(1), Lit::x(2), Lit::x(3));
            s.add(Clause::new(vec![a, b], vec![])).unwrap();
            assert_eq!(s.by_anchor.get(&b).map(Vec::len), Some(1));
            // a clause with a head takes no anchor
            s.add(Clause::new(vec![a, c], vec![Lit::y(1)])).unwrap();
            assert_eq!(s.anchored(), 1);
            // a, c and y(2) hold none: the greatest, c
            s.add(Clause::new(vec![Lit::y(2), a, c], vec![])).unwrap();
            assert_eq!(s.by_anchor.get(&c).map(Vec::len), Some(1));
            // b and c hold one, y(2) none, though it sorts below the atoms over x
            assert!(Lit::y(2) < b);
            s.add(Clause::new(vec![Lit::y(2), b, c], vec![])).unwrap();
            assert_eq!(s.by_anchor.get(&Lit::y(2)).map(Vec::len), Some(1));
            assert_eq!(s.anchored(), 3);
            s.check_anchor_layout();
        });
    }

    #[test]
    fn the_metered_search_stops_inside_a_bucket() {
        with_anchor_contradictions(true, || {
            // the balanced choice spreads such clauses over their bodies, so the test
            // builds one bucket of four by hand: only the last holds y(13)
            let mut s = Store::default();
            with_anchor_contradictions(false, || {
                for k in 0..4u32 {
                    s.add(Clause::new(vec![Lit::x(1), Lit::y(10 + k)], vec![]))
                        .unwrap();
                }
            });
            let ids = std::mem::take(&mut s.empty);
            assert_eq!(ids.len(), 4);
            s.by_anchor.insert(Lit::x(1), ids);
            let body = [Lit::y(13), Lit::x(1)];
            let sig = body.iter().fold(0, |g, l| g | l.sig_bit());
            let mut left = usize::MAX;
            let full = s.subsumed_with(&body, &[], sig, &mut |n| {
                left -= n;
                true
            });
            assert_eq!(full, Some(true));
            let reads = usize::MAX - left;
            for allowed in 0..reads {
                let mut budget = allowed;
                let cut = s.subsumed_with(&body, &[], sig, &mut |n| {
                    if budget < n {
                        return false;
                    }
                    budget -= n;
                    true
                });
                assert_eq!(cut, None, "{allowed} of {reads} reads");
            }
        });
    }

    #[test]
    fn the_anchored_search_answers_as_the_scan_under_random_insertions() {
        for arms in [[true, true], [false, false], [true, false], [false, true]] {
            let mut rng = 0x9E37_79B9_7F4A_7C15u64;
            let mut total = anchor_probe::Census::default();
            for round in 0..40 {
                let mut s = Store::default();
                let ((), seen) = anchor_probe::observe(true, || {
                    for step in 0..120 {
                        let on = arms[(step / 30) % 2];
                        with_anchor_contradictions(on, || {
                            let c = small_clause(&mut rng, 3, if step % 3 == 0 { 0 } else { 2 });
                            let bound = s.add_growth_bound(&c).expect("a bound");
                            let before = s.bytes();
                            if let Some(delta) = s.add(c) {
                                assert!(delta <= bound, "round {round}: {delta} over {bound}");
                                assert_eq!(s.bytes(), before + delta);
                            }
                            s.check_anchor_layout();
                            let q = small_clause(&mut rng, 4, 3);
                            let qs = q.sig();
                            let metered = s.subsumed_with(q.body(), q.head(), qs, &mut |_| true);
                            assert_eq!(metered, Some(s.subsumed(&q, qs)));
                        });
                    }
                });
                assert!(seen.checked > 0);
                total.conditional += seen.conditional;
                total.anchored_hits += seen.anchored_hits;
            }
            // a store whose first insertions are not anchored meets few later
            // contradictions that the earlier ones do not subsume
            if arms[0] {
                assert!(total.conditional > 0, "{arms:?}: {total:?}");
                assert!(total.anchored_hits > 0, "{arms:?}: {total:?}");
            } else if !arms[1] {
                assert_eq!(total.anchored_hits, 0);
            }
        }
    }

    #[test]
    fn a_clone_keeps_the_anchors_and_their_bytes() {
        with_anchor_contradictions(true, || {
            let mut s = Store::default();
            let mut rng = 7u64;
            for _ in 0..200 {
                let _ = s.add(small_clause(&mut rng, 3, 1));
            }
            assert!(s.anchored() > 0);
            let copy = s.clone();
            copy.check_anchor_layout();
            assert_eq!(copy.anchored(), s.anchored());
            assert_eq!(copy.bytes(), copy.scan_bytes());
        });
    }

    #[test]
    fn literals_pack_and_unpack() {
        let l = Lit::f(123_456, 789);
        assert_eq!((l.kind(), l.fun(), l.atom()), (F, 123_456, 789));
        assert!(Lit::rl(5, 0) > Lit::f(5, u32::MAX));
        assert_eq!(Lit::eq(Term::Fun(3), Term::Fun(3)), Made::True);
        assert_eq!(Lit::ne(Term::Y, Term::Y), Made::False);
        let Made::Lit(e) = Lit::eq(Term::Y, Term::Fun(9)) else {
            panic!()
        };
        assert_eq!((e.kind(), e.fun(), e.term()), (EQ, 9, Term::Y));
        let Made::Lit(g) = Lit::eq(Term::Fun(9), Term::Fun(4)) else {
            panic!()
        };
        assert!(g.succ_key() > e.succ_key());
        assert!(Lit::f(9, 1).succ_key() > g.succ_key());
        assert!(Lit::x(1) > Lit::ry(u32::MAX));
    }

    #[test]
    fn the_index_by_successor_literal_is_counted() {
        // what the run's estimate is handed covers what the index holds, from its first
        // key on, with a key per clause and with many clauses under one key
        let mut s = Store::default();
        let mut counted = 0;
        let held = |s: &Store| {
            table_bytes(s.by_succ.capacity(), 32)
                + s.by_succ.values().map(|v| v.capacity() * 4).sum::<usize>()
        };
        for i in 0..5000u32 {
            s.index_succ(Lit::f(i % 97, i), i);
            counted += s.take_grown();
            assert!(
                counted >= held(&s),
                "{counted} counted for {} held",
                held(&s)
            );
        }
        for i in 0..5000u32 {
            s.index_succ(Lit::f(1, 0), i);
            counted += s.take_grown();
            assert!(
                counted >= held(&s),
                "{counted} counted for {} held",
                held(&s)
            );
        }
        assert_eq!(s.take_grown(), 0, "the bytes are handed over once");
    }

    /// A role's inverse for the tests: roles pair up as 2k and 2k + 1.
    fn inv(r: Role) -> Option<Role> {
        Some(r ^ 1)
    }

    #[test]
    fn a_literal_the_packed_forms_hold_stays_packed() {
        use RTerm::*;
        let lits = Lits::default();
        let cases = [
            (XLit::Atom(4, X), Lit::x(4)),
            (XLit::Atom(4, Y), Lit::y(4)),
            (XLit::Atom(4, Fx(9)), Lit::f(9, 4)),
            (XLit::Role(2, Y, X), Lit::ry(2)),
            (XLit::Role(2, X, Y), Lit::ry(3)),
            (XLit::Role(2, X, Fx(9)), Lit::rl(9, 2)),
            (XLit::Role(2, Fx(9), X), Lit::rl(9, 3)),
        ];
        for (x, l) in cases {
            assert_eq!(lits.lit(x, inv), Made::Lit(l), "{x:?}");
            assert_eq!(lits.view(l, inv), x.canon(inv), "{x:?}");
        }
        for (a, b) in [(Fx(9), Y), (Y, Fx(9)), (Fx(3), Fx(9))] {
            let Made::Lit(e) = lits.lit(XLit::Eq(a, b), inv) else {
                panic!()
            };
            assert_eq!(e.kind(), EQ);
            assert_eq!(lits.view(e, inv), XLit::Eq(a, b).canon(inv));
            let Made::Lit(n) = lits.lit(XLit::Ne(a, b), inv) else {
                panic!()
            };
            assert_eq!(n.kind(), NE);
        }
        assert!(lits.is_empty(), "nothing packed is interned");
    }

    #[test]
    fn a_literal_with_a_constant_is_interned_once() {
        use RTerm::*;
        let lits = Lits::default();
        let get = |x: XLit| match lits.lit(x, inv) {
            Made::Lit(l) => l,
            m => panic!("{x:?} gave {m:?}"),
        };
        let a = get(XLit::Atom(5, C(1)));
        assert_eq!(a.kind(), XL);
        assert_eq!(get(XLit::Atom(5, C(1))), a);
        assert_ne!(get(XLit::Atom(5, C(2))), a);
        assert_ne!(get(XLit::Atom(6, C(1))), a);
        // an equality's terms and a role atom's direction have one form
        assert_eq!(get(XLit::Eq(X, C(3))), get(XLit::Eq(C(3), X)));
        assert_ne!(get(XLit::Eq(X, C(3))), get(XLit::Ne(X, C(3))));
        assert_eq!(get(XLit::Role(4, X, C(3))), get(XLit::Role(5, C(3), X)));
        assert_ne!(get(XLit::Role(4, X, C(3))), get(XLit::Role(4, C(3), X)));
        // the loop and the equality of x and y have no packed form
        assert_eq!(get(XLit::Role(4, X, X)).kind(), XL);
        assert_eq!(get(XLit::Eq(X, Y)).kind(), XL);
        assert_eq!(get(XLit::Atom(5, Fc(9, 2))).kind(), XL);
        assert_eq!(lits.lit(XLit::Eq(C(3), C(3)), inv), Made::True);
        assert_eq!(lits.lit(XLit::Ne(C(3), C(3)), inv), Made::False);
        assert_eq!(
            lits.view(get(XLit::Role(5, C(3), X)), inv),
            XLit::Role(4, X, C(3))
        );
        assert_eq!(lits.view(a, inv), XLit::Atom(5, C(1)));
        assert!(lits.bytes() > 0);
    }

    #[test]
    fn a_loop_by_a_role_or_its_inverse_is_one_literal() {
        use RTerm::*;
        let lits = Lits::default();
        for t in [X, C(0)] {
            assert_eq!(
                lits.lit(XLit::Role(4, t, t), inv),
                lits.lit(XLit::Role(5, t, t), inv)
            );
        }
    }

    #[test]
    fn the_interned_literals_map_is_counted_by_its_entries() {
        let lits = Lits::default();
        for i in 0..5000 {
            lits.lit(XLit::Atom(i, RTerm::C(1)), inv);
        }
        let map = table_bytes(
            lits.ids.lock().capacity(),
            std::mem::size_of::<(XLit, u32)>(),
        )
            // the segments of 1,024, 2,048 and 4,096 records that 5,000 fill
            + 7168 * std::mem::size_of::<OnceLock<XLit>>();
        assert!(
            lits.bytes() >= map,
            "{} counted for a map of {map}",
            lits.bytes()
        );
    }

    #[test]
    fn interned_literals_sort_after_the_packed_ones_and_no_order_selects_them() {
        let lits = Lits::default();
        let Made::Lit(g) = lits.lit(XLit::Atom(1, RTerm::C(0)), inv) else {
            panic!()
        };
        let Made::Lit(e) = lits.lit(XLit::Eq(RTerm::Fx(u32::MAX >> 3), RTerm::Y), inv) else {
            panic!()
        };
        for l in [
            Lit::y(9),
            Lit::ry(9),
            Lit::x(9),
            Lit::f(9, 9),
            Lit::rl(9, 9),
            e,
        ] {
            assert!(g > l, "{l:?}");
        }
        // the order of the runs without constants never selects an interned literal
        let c = Clause::new(vec![], vec![Lit::x(3), g]);
        let mut max = Vec::new();
        c.maximal(&Index::default(), &mut max);
        assert!(max.iter().all(|l| l.kind() != XL), "{max:?}");
    }

    #[test]
    fn workers_intern_one_literal_once() {
        let lits = Lits::default();
        let ids: Vec<Vec<Lit>> = std::thread::scope(|s| {
            let hs: Vec<_> = (0..4)
                .map(|_| {
                    s.spawn(|| {
                        (0..3000u32)
                            .map(
                                |i| match lits.lit(XLit::Atom(i % 1500, RTerm::C(i % 7)), inv) {
                                    Made::Lit(l) => l,
                                    _ => unreachable!(),
                                },
                            )
                            .collect()
                    })
                })
                .collect();
            hs.into_iter().map(|h| h.join().unwrap()).collect()
        });
        assert!(ids.windows(2).all(|w| w[0] == w[1]));
        // i mod 1500 and i mod 7 repeat together only after 10,500
        assert_eq!(lits.len(), 3000);
        for (i, l) in ids[0].iter().enumerate() {
            let i = i as u32;
            assert_eq!(lits.view(*l, inv), XLit::Atom(i % 1500, RTerm::C(i % 7)));
        }
    }

    /// An index with expressions from different ranks of the rooted order.
    fn ranked() -> (Index, [Ex; 6]) {
        use super::super::index::{Axioms, Interner, RoleName};
        use crate::model::{Class, ObjectProperty};
        let mut it = Interner::new();
        let a = it.class(&Class::new("urn:t:a"));
        let b = it.class(&Class::new("urn:t:b"));
        let fresh = it.node(Node::Fresh(0));
        let r = it.role(RoleName::Object(ObjectProperty::new("urn:t:r")));
        let e = it.node(Node::Exist(r, a));
        let diagonal = it.node(Node::SelfLoop(r));
        let datatype = it.node(Node::DtAtom(0));
        let ix = Index::build(&Axioms::default(), &mut it, None, &|| false).unwrap();
        (ix, [a, b, fresh, e, diagonal, datatype])
    }

    /// Every literal of a small signature, by where it can occur: those of a context other
    /// than the root, and those of the root, which mentions no x and no `f(x)`.
    fn universes(classes: &[Ex]) -> [Vec<XLit>; 2] {
        let all = universe(classes);
        let fc = |t: &RTerm| matches!(t, RTerm::Fc(..));
        let xs = |t: &RTerm| matches!(t, RTerm::X | RTerm::Fx(_));
        let terms = |l: &XLit| match *l {
            XLit::Atom(_, a) => vec![a],
            XLit::Role(_, a, b) | XLit::Eq(a, b) | XLit::Ne(a, b) => vec![a, b],
        };
        [
            all.iter()
                .filter(|l| !terms(l).iter().any(fc))
                .copied()
                .collect(),
            all.iter()
                .filter(|l| !terms(l).iter().any(xs))
                .copied()
                .collect(),
        ]
    }

    /// Every literal of a small signature: atoms and role atoms over the terms of a context
    /// and of the root, and equalities and inequalities of a-terms.
    fn universe(classes: &[Ex]) -> Vec<XLit> {
        use RTerm::*;
        let terms = [X, Y, Fx(1), Fx(2), C(0), C(1)];
        let root = [Y, C(0), C(1), Fc(1, 0), Fc(2, 1)];
        let mut out = Vec::new();
        for ts in [&terms[..], &root[..]] {
            for &t in ts {
                for &c in classes {
                    out.push(XLit::Atom(c, t));
                }
            }
        }
        // the role atoms of Definition 2
        let pairs = [
            (X, X),
            (X, Y),
            (Y, X),
            (X, Fx(1)),
            (Fx(2), X),
            (X, C(0)),
            (C(1), X),
            (C(0), Y),
            (Y, C(1)),
            (C(0), C(1)),
            (C(1), Fc(1, 1)),
            (Fc(2, 0), C(0)),
        ];
        for (a, b) in pairs {
            for r in [4, 5] {
                out.push(XLit::Role(r, a, b).canon(inv));
            }
        }
        let all = [X, Y, Fx(1), Fx(2), C(0), C(1)];
        for &a in &all {
            for &b in &all {
                if a < b {
                    out.push(XLit::Eq(a, b));
                    out.push(XLit::Ne(a, b));
                }
            }
        }
        for (a, b) in [(Fc(1, 0), C(1)), (Fc(2, 1), Fc(1, 0)), (Y, Fc(1, 1))] {
            out.push(XLit::Eq(a, b).canon(inv));
        }
        out.sort_by_key(|l| format!("{l:?}"));
        out.dedup();
        out
    }

    #[test]
    fn the_rooted_order_is_a_strict_order() {
        for ground_total in [false, true] {
            strict_order(ground_total);
        }
    }

    fn strict_order(ground_total: bool) {
        let (ix, [a, b, fresh, e, ..]) = ranked();
        let lits = Lits::default();
        let o = Rooted {
            ix: &ix,
            lits: &lits,
            inv: &inv,
            ground_total,
            total_named: false,
        };
        for u in universes(&[a, b, fresh, e]) {
            let gt: Vec<Vec<bool>> = u
                .iter()
                .map(|&p| u.iter().map(|&q| o.gt(p, q)).collect())
                .collect();
            for i in 0..u.len() {
                assert!(!gt[i][i], "{:?} above itself", u[i]);
                for j in 0..u.len() {
                    assert!(
                        !(gt[i][j] && gt[j][i]),
                        "{:?} and {:?} above each other",
                        u[i],
                        u[j]
                    );
                    if gt[i][j] {
                        for k in 0..u.len() {
                            assert!(
                                !gt[j][k] || gt[i][k],
                                "{:?} > {:?} > {:?} but not the first above the last",
                                u[i],
                                u[j],
                                u[k]
                            );
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn the_rooted_order_keeps_the_admissibility_conditions() {
        use RTerm::*;
        let (ix, [a, b, fresh, e, ..]) = ranked();
        let lits = Lits::default();
        let o = Rooted {
            ix: &ix,
            lits: &lits,
            inv: &inv,
            ground_total: false,
            total_named: false,
        };
        let u = universe(&[a, b, fresh, e]);
        let consts = |l: &XLit| {
            let (ts, n) = Rooted::args(*l);
            ts[..n].iter().any(|t| matches!(t, C(_)))
        };
        let mentions_y = |l: &XLit| {
            let (ts, n) = Rooted::args(*l);
            ts[..n].contains(&Y)
        };
        let fun_free = |l: &XLit| {
            let (ts, n) = Rooted::args(*l);
            !ts[..n].iter().any(|t| matches!(t, Fx(_) | Fc(..)))
        };
        for &p in &u {
            if !matches!(p, XLit::Atom(..) | XLit::Role(..)) {
                continue;
            }
            for &q in &u {
                if !matches!(q, XLit::Atom(..) | XLit::Role(..)) || !o.gt(p, q) {
                    continue;
                }
                // condition 5: a function-free atom that mentions y or a constant is above
                // only atoms with its terms replaced by smaller ones
                if fun_free(&p) && (mentions_y(&p) || consts(&p)) {
                    assert!(o.smaller_terms(p, q), "{p:?} above {q:?}");
                }
                // condition C2 of Theorem 2: a named class over x is above only literals
                // that mention y
                if let XLit::Atom(c, X) = p
                    && (c == a || c == b)
                {
                    assert!(mentions_y(&q), "{p:?} above {q:?}");
                }
            }
            // condition 2: an atom is above x, and no constant is above an atom
            assert!(o.t_gt(OTerm::P(p), OTerm::A(X)));
            for c in [C(0), C(1)] {
                assert!(!o.t_gt(OTerm::A(c), OTerm::P(p)));
            }
        }
        // condition 3: x and y are incomparable with constants, and f(x) is above them
        for s in [X, Y] {
            for c in [C(0), C(1)] {
                assert!(!Rooted::a_gt(s, c) && !Rooted::a_gt(c, s));
            }
        }
        assert!(Rooted::a_gt(Fx(1), C(1)) && Rooted::a_gt(X, Y) && Rooted::a_gt(Fx(2), Fx(1)));
        // monotonicity: a smaller term in an atom gives a smaller atom
        for c in [a, fresh] {
            assert!(o.gt(XLit::Atom(c, Fx(1)), XLit::Atom(c, X)));
            assert!(o.gt(XLit::Atom(c, X), XLit::Atom(c, Y)));
            assert!(o.gt(XLit::Atom(c, C(1)), XLit::Atom(c, C(0))));
            assert!(o.gt(XLit::Atom(c, Fc(1, 1)), XLit::Atom(c, C(1))));
        }
    }

    /// Item 804's shared order on ground literals makes them totally ordered, with a role
    /// atom above a class atom and an atom above an equality or inequality of constants,
    /// and otherwise adds only that a ground atom is above every equality of a constant.
    #[test]
    fn the_shared_ground_order_is_total_and_adds_only_ground_comparisons() {
        use RTerm::*;
        let (ix, [a, b, fresh, e, ..]) = ranked();
        let lits = Lits::default();
        let weak = Rooted {
            ix: &ix,
            lits: &lits,
            inv: &inv,
            ground_total: false,
            total_named: false,
        };
        let total = Rooted {
            ix: &ix,
            lits: &lits,
            inv: &inv,
            ground_total: true,
            total_named: false,
        };
        let u = universe(&[a, b, fresh, e]);
        let mut ground = 0;
        for &p in &u {
            for &q in &u {
                if Rooted::plain_ground(p) && Rooted::plain_ground(q) {
                    ground += 1;
                    assert!(
                        p == q || total.gt(p, q) != total.gt(q, p),
                        "{p:?} and {q:?} not ordered"
                    );
                    if weak.gt(p, q) {
                        assert!(total.gt(p, q), "{p:?} above {q:?} only without the order");
                    }
                } else if !(Rooted::plain_ground(p) && matches!(q, XLit::Eq(..) | XLit::Ne(..))) {
                    assert_eq!(weak.gt(p, q), total.gt(p, q), "{p:?} against {q:?} changed");
                } else if weak.gt(p, q) {
                    assert!(total.gt(p, q), "{p:?} above {q:?} only without the order");
                }
            }
        }
        assert!(ground > 0);
        assert!(total.gt(XLit::Role(4, C(0), C(1)).canon(inv), XLit::Atom(a, C(1))));
        assert!(total.gt(XLit::Atom(a, C(0)), XLit::Ne(C(0), C(1))));
        assert!(total.gt(XLit::Atom(a, C(0)), XLit::Eq(C(0), C(1))));
        assert!(total.gt(XLit::Atom(a, C(0)), XLit::Eq(X, C(1))));
        assert!(!total.gt(XLit::Atom(a, C(0)), XLit::Eq(Fx(1), C(1))));
        assert!(!total.gt(XLit::Atom(a, C(0)), XLit::Atom(a, X)));
        assert!(!total.gt(XLit::Atom(a, X), XLit::Atom(a, C(0))));
    }

    #[test]
    fn a_rooted_clause_keeps_every_incomparable_maximal_literal() {
        use RTerm::*;
        let (ix, [a, b, fresh, e, ..]) = ranked();
        let lits = Lits::default();
        let o = Rooted {
            ix: &ix,
            lits: &lits,
            inv: &inv,
            ground_total: false,
            total_named: false,
        };
        let l = |x: XLit| match lits.lit(x, inv) {
            Made::Lit(l) => l,
            m => panic!("{m:?}"),
        };
        let mut max = Vec::new();
        // two named classes and a ground atom beside them are all maximal
        let ground = l(XLit::Atom(a, C(0)));
        let c = Clause::new(vec![], vec![Lit::x(a), Lit::x(b), ground, Lit::y(a)]);
        c.maximal_rooted(&o, &mut max);
        max.sort_unstable();
        let mut want = vec![Lit::x(a), Lit::x(b), ground];
        want.sort_unstable();
        assert_eq!(max, want);
        // a fresh class is above the named ones, but not above the ground atom
        let c = Clause::new(vec![], vec![Lit::x(a), Lit::x(fresh), ground]);
        c.maximal_rooted(&o, &mut max);
        max.sort_unstable();
        let mut want = vec![Lit::x(fresh), ground];
        want.sort_unstable();
        assert_eq!(max, want);
        // an atom over a successor term is above all of them, and x ≈ u beside it stays
        // maximal only when nothing is above it
        let xu = l(XLit::Eq(X, C(0)));
        // every atom is above x, so an atom over u is above x ≈ u
        let c = Clause::new(vec![], vec![Lit::x(a), Lit::f(e, b), ground, xu]);
        c.maximal_rooted(&o, &mut max);
        assert_eq!(max, vec![Lit::f(e, b)]);
        let c = Clause::new(vec![], vec![Lit::x(a), ground, xu]);
        c.maximal_rooted(&o, &mut max);
        max.sort_unstable();
        let mut want = vec![Lit::x(a), ground];
        want.sort_unstable();
        assert_eq!(max, want, "the ground atom is above x ≈ u");
        // a named class over x is not
        let c = Clause::new(vec![], vec![Lit::x(a), xu]);
        c.maximal_rooted(&o, &mut max);
        assert_eq!(max.len(), 2, "{max:?}");
        let eq = l(XLit::Eq(Fx(1), C(0)));
        let c = Clause::new(vec![], vec![Lit::x(a), eq, ground]);
        c.maximal_rooted(&o, &mut max);
        max.sort_unstable();
        let mut want = vec![eq, ground];
        want.sort_unstable();
        assert_eq!(max, want);
        // the larger of two constants, and a head over y alone has none
        let c = Clause::new(vec![], vec![ground, l(XLit::Atom(a, C(1)))]);
        c.maximal_rooted(&o, &mut max);
        assert_eq!(max, vec![l(XLit::Atom(a, C(1)))]);
        let c = Clause::new(vec![], vec![Lit::y(a), Lit::ry(4), l(XLit::Eq(X, Y))]);
        c.maximal_rooted(&o, &mut max);
        assert!(max.is_empty(), "{max:?}");
    }

    #[test]
    fn rooted_maxima_match_pairwise_selection() {
        use RTerm::*;
        let (ix, [a, b, fresh, e, diagonal, datatype]) = ranked();
        let lits = Lits::default();
        let local = [
            XLit::Atom(a, X),
            XLit::Atom(b, X),
            XLit::Atom(fresh, X),
            XLit::Atom(e, X),
            XLit::Atom(diagonal, X),
            XLit::Atom(datatype, X),
            XLit::Role(4, X, X),
        ];
        let successor = [
            XLit::Atom(a, Fx(1)),
            XLit::Atom(datatype, Fx(1)),
            XLit::Role(4, X, Fx(1)),
            XLit::Role(5, Fx(2), Fx(2)),
            XLit::Atom(a, Fc(1, 0)),
            XLit::Role(5, Fc(1, 1), C(0)),
        ];
        let ground = [
            XLit::Atom(a, C(0)),
            XLit::Atom(a, C(1)),
            XLit::Atom(b, C(0)),
            XLit::Atom(datatype, C(0)),
            XLit::Role(4, C(0), C(1)),
            XLit::Role(5, C(1), C(0)),
            XLit::Role(5, C(1), C(1)),
        ];
        let other = [
            XLit::Atom(a, Y),
            XLit::Role(5, X, Y),
            XLit::Role(4, Y, Y),
            XLit::Role(4, X, C(0)),
            XLit::Role(4, Y, C(0)),
            XLit::Eq(X, Y),
            XLit::Eq(X, C(0)),
            XLit::Eq(X, C(1)),
            XLit::Eq(Fc(1, 0), C(1)),
            XLit::Ne(C(0), C(1)),
            XLit::Ne(Fx(1), Y),
        ];
        let encode = |p| match lits.lit(p, inv) {
            Made::Lit(lit) => lit,
            other => panic!("unexpected {other:?} for {p:?}"),
        };
        assert_eq!(
            encode(XLit::Role(4, C(0), C(1))),
            encode(XLit::Role(5, C(1), C(0))),
            "the inverse spellings coalesce"
        );
        let small: Vec<_> = [&local[..], &successor, &ground, &other]
            .into_iter()
            .flatten()
            .copied()
            .map(encode)
            .collect();

        for ground_total in [false, true] {
            let order = Rooted {
                ix: &ix,
                lits: &lits,
                inv: &inv,
                ground_total,
                total_named: false,
            };
            let mut actual = vec![Lit::x(b)];
            let mut check = |head| {
                let clause = Clause::new(vec![], head);
                let head = clause.head();
                let expected: Vec<_> = head
                    .iter()
                    .copied()
                    .filter(|&lit| {
                        let p = order.view(lit);
                        !Rooted::over_y(p)
                            && !head.iter().any(|&other| {
                                let w = order.view(other);
                                !(Rooted::over_y(w) && matches!(p, XLit::Ne(..))) && order.gt(w, p)
                            })
                    })
                    .collect();
                clause.maximal_rooted(&order, &mut actual);
                // Preserving the ordered literals also preserves every selection bit by head index.
                assert_eq!(actual, expected, "ground_total={ground_total}, {head:?}");
            };

            check(vec![]);
            for (i, &first) in small.iter().enumerate() {
                check(vec![first]);
                for (j, &second) in small.iter().enumerate().skip(i + 1) {
                    check(vec![first, second]);
                    for &third in &small[j + 1..] {
                        check(vec![first, second, third]);
                    }
                }
            }
            for shape in [&local[..], &successor, &ground] {
                check(shape.iter().copied().map(encode).collect());
            }
            check(small.clone());
        }
    }

    #[test]
    fn an_inequality_and_an_equality_of_x_and_y_can_be_maximal() {
        use RTerm::*;
        let (ix, [a, ..]) = ranked();
        let lits = Lits::default();
        let o = Rooted {
            ix: &ix,
            lits: &lits,
            inv: &inv,
            ground_total: false,
            total_named: false,
        };
        let mut max = Vec::new();
        for x in [XLit::Ne(X, Y), XLit::Eq(X, Y)] {
            let Made::Lit(l) = lits.lit(x, inv) else {
                panic!()
            };
            // Eq rewrites x in both with x ≈ u, and x ≉ y is no predecessor trigger
            Clause::new(vec![Lit::x(a)], vec![l]).maximal_rooted(&o, &mut max);
            assert_eq!(max, vec![l], "{x:?}");
        }
    }

    #[test]
    fn the_index_by_interned_literal_is_counted_by_what_it_holds() {
        use RTerm::*;
        let (ix, [a, ..]) = ranked();
        let lits = Lits::default();
        let o = Rooted {
            ix: &ix,
            lits: &lits,
            inv: &inv,
            ground_total: false,
            total_named: false,
        };
        let Made::Lit(g) = lits.lit(XLit::Atom(a, C(0)), inv) else {
            panic!()
        };
        // the index by interned literal, and the index by term beside it
        let held = |s: &Store| {
            table_bytes(s.by_xl.capacity(), 32)
                + s.by_xl.values().map(|v| v.capacity() * 4).sum::<usize>()
                + s.terms.as_ref().map_or(0, |t| t.bytes())
        };
        let mut s = Store::default();
        let mut max = Vec::new();
        let mut counted = 0;
        for i in 0..2000 {
            s.add(Clause::new(vec![Lit::x(1000 + i)], vec![g]));
            s.next(&ix, Some(&o), &mut max);
            counted += s.take_grown();
            assert!(
                counted >= held(&s),
                "{counted} counted for {} held",
                held(&s)
            );
        }
        // one key holds every clause, so what is counted grows with the list alone
        assert!(
            counted <= 2 * held(&s) + 64,
            "{counted} counted for {} held",
            held(&s)
        );
    }

    #[test]
    fn a_rooted_store_indexes_every_maximal_literal() {
        use RTerm::*;
        let (ix, [a, b, _, e, ..]) = ranked();
        let lits = Lits::default();
        let o = Rooted {
            ix: &ix,
            lits: &lits,
            inv: &inv,
            ground_total: false,
            total_named: false,
        };
        let Made::Lit(g) = lits.lit(XLit::Atom(a, C(0)), inv) else {
            panic!()
        };
        let Made::Lit(fu) = lits.lit(XLit::Eq(Fx(e), C(0)), inv) else {
            panic!()
        };
        let mut s = Store::default();
        s.add(Clause::new(vec![], vec![Lit::x(a), Lit::x(b), g]));
        // f(x) ≈ u and f(x) ≈ y are incomparable, and both are maximal
        let Made::Lit(fy) = Lit::eq(Term::Fun(e), Term::Y) else {
            panic!()
        };
        s.add(Clause::new(vec![], vec![fy, fu]));
        let mut max = Vec::new();
        let i = s.next(&ix, Some(&o), &mut max).unwrap();
        let j = s.next(&ix, Some(&o), &mut max).unwrap();
        let (i, j) = if s.maxima(i).len() == 3 {
            (i, j)
        } else {
            (j, i)
        };
        assert_eq!(s.maxima(i).len(), 3);
        assert_eq!(s.with_x(a).collect::<Vec<_>>(), vec![i]);
        assert_eq!(s.with_x(b).collect::<Vec<_>>(), vec![i]);
        assert_eq!(s.by_xl.get(&g), Some(&vec![i]));
        assert_eq!(s.by_xl.get(&fu), Some(&vec![j]));
        assert_eq!(s.with_succ(fy).collect::<Vec<_>>(), vec![j]);
        assert_eq!(s.over(e).collect::<Vec<_>>(), vec![(j, fy)]);
        assert_eq!(s.max_of(i, |l| l == g), Some(g));
        assert!(s.take_grown() > 0);
    }

    #[test]
    fn a_held_unit_is_the_last_clause_of_its_bucket() {
        let l = Lit::x(100);
        let mut s = Store::default();
        assert!(!s.holds_unit(l, false));
        // Older clauses ending in `l` that the unit retires stay in the bucket.
        for i in 0..8 {
            assert!(s.add(Clause::new(vec![Lit::x(i)], vec![l])).is_some());
        }
        assert!(!s.holds_unit(l, false));
        assert!(s.add(Clause::new(vec![], vec![l])).is_some());
        assert_eq!(s.by_last[&l].len(), 9);
        assert!((0..8).all(|i| s.is_dead(i)));
        assert!(s.holds_unit(l, false));
        // A later clause ending in `l` is subsumed and leaves the unit last.
        assert!(
            s.add(Clause::new(vec![Lit::x(50)], vec![Lit::x(60), l]))
                .is_none()
        );
        assert_eq!(s.by_last[&l].len(), 9);
        // Root provenance is checked on the same clause.
        assert!(!s.holds_unit(l, true));
        s.clauses.last_mut().unwrap().fact = true;
        assert!(s.holds_unit(l, true));
        // A retired unit with no live replacement holds nothing.
        s.kill_head(l);
        assert!(!s.holds_unit(l, false));
        assert!(!s.holds_unit(l, true));
        // A live clause that is not a unit, added after the retired unit, holds nothing.
        assert!(s.add(Clause::new(vec![Lit::x(50)], vec![l])).is_some());
        assert!(!s.holds_unit(l, false));
        // A new unit retires it and is the last entry again.
        assert!(s.add(Clause::new(vec![], vec![l])).is_some());
        assert!(s.holds_unit(l, false));
        assert!(!s.holds_unit(l, true));
        assert!(!s.holds_unit(Lit::x(101), false));
        s.check_cands();
    }

    /// Item 712: the search for a subsuming clause, which skips entries by their copied
    /// signature and dead hint, answers as a scan of every clause does, through backward
    /// subsumption, retired heads, empty heads, and dead flags that a test sets on the
    /// clause alone, which leave the hint live.
    #[test]
    fn the_subsumption_buckets_answer_as_a_scan_of_every_clause() {
        let mut seed = 0x9e37_79b9_7f4a_7c15u64;
        let mut next = |n: u64| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed % n
        };
        for round in 0..40 {
            let mut s = Store::default();
            let mut subsumed = 0;
            for _ in 0..200 {
                let lits = |n: u64, next: &mut dyn FnMut(u64) -> u64| -> Vec<Lit> {
                    (0..n).map(|_| Lit::x(next(12) as u32 + 1)).collect()
                };
                // the empty clause would subsume every later one, so a clause with an
                // empty head has a body
                let nh = next(4);
                let nb = next(3) + u64::from(nh == 0);
                let body = lits(nb, &mut next);
                let head = lits(nh, &mut next);
                let c = Clause::new(body, head);
                let want = s.subsumed_by_every(c.body(), c.head());
                assert_eq!(s.subsumed(&c, c.sig()), want, "round {round}");
                let added = s.add(c).is_some();
                assert_eq!(added, !want, "round {round}");
                subsumed += usize::from(want);
                match next(20) {
                    0 => s.kill_head(Lit::x(next(12) as u32 + 1)),
                    1 if !s.clauses.is_empty() => {
                        let i = next(s.clauses.len() as u64) as usize;
                        s.clauses[i].dead = true;
                    }
                    _ => {}
                }
                s.check_cands();
                assert_eq!(s.bytes(), s.scan_bytes());
            }
            assert!(subsumed > 0, "round {round} subsumed nothing");
            assert!(
                (0..s.clauses.len()).any(|i| s.is_dead(i)),
                "round {round} killed nothing"
            );
        }
    }

    #[test]
    fn the_table_hands_back_what_it_holds() {
        let t = Table::default();
        let ids: Vec<u32> = (0..3000)
            .map(|i| t.push(Clause::new(vec![], vec![Lit::x(i)])))
            .collect();
        for (i, id) in ids.into_iter().enumerate() {
            assert_eq!(t.get(id).head(), &[Lit::x(i as u32)]);
        }
    }

    #[test]
    fn clause_blocker_checks_exact_subsumption_and_charges_every_inspected_entry() {
        let mut s = Store::default();
        let (p, q, r, g1, g2, w2) = (10, 11, 12, 20, 21, 22);
        // C: P -> Q v G2 (also present in store so we verify C never self-blocks)
        let c = Clause::new(vec![Lit::x(p)], vec![Lit::x(q), Lit::x(g2)]);
        s.add(c.clone());
        // Dead and non-subsuming clauses carrying G1 must still be counted as reads.
        let dead_id = s
            .add(Clause::new(
                vec![Lit::x(p)],
                vec![Lit::x(q), Lit::x(r), Lit::x(g1)],
            ))
            .is_some();
        assert!(dead_id);
        s.clauses.last_mut().unwrap().dead = true;
        // Clause with extra literal R outside Q v W2 v {G1} must NOT block C.
        s.add(Clause::new(
            vec![Lit::x(p)],
            vec![Lit::x(q), Lit::x(r), Lit::x(g1)],
        ));
        // Clause with extra body literal R must NOT block C.
        s.add(Clause::new(
            vec![Lit::x(p), Lit::x(r)],
            vec![Lit::x(q), Lit::x(g1)],
        ));
        // Clause whose head contains G2 itself must NOT block C (resolved G2 is excluded).
        s.add(Clause::new(vec![Lit::x(p)], vec![Lit::x(g1), Lit::x(g2)]));

        let mut reads = 0usize;
        let hit = s.has_clause_blocker(
            c.body(),
            c.head(),
            Lit::x(g2),
            Lit::x(w2),
            &[g1],
            16,
            &mut reads,
            |_| true,
        );
        assert!(!hit, "non-subsuming clauses must not block C");
        assert_eq!(
            reads, 9,
            "setup (1 body + 2 head + 1 blocker), 1 blocker-key probe, and 4 by_lit entries must be counted"
        );

        // Stopping early via keep_going must terminate the scan and return false.
        let mut reads_stop = 0usize;
        let mut ticks = 0usize;
        let hit_stop = s.has_clause_blocker(
            c.body(),
            c.head(),
            Lit::x(g2),
            Lit::x(w2),
            &[g1],
            2,
            &mut reads_stop,
            |r| {
                ticks += 1;
                *r = 0;
                false
            },
        );
        assert!(!hit_stop);
        assert_eq!(ticks, 1);

        // Long blocker-key lists that miss `by_lit` completely must still charge setup and
        // key probes and abort when `keep_going` returns false.
        let missed: Vec<Ex> = (100..164).collect();
        let mut missed_reads = 0usize;
        let hit_missed = s.has_clause_blocker(
            c.body(),
            c.head(),
            Lit::x(g2),
            Lit::x(w2),
            &missed,
            1024,
            &mut missed_reads,
            |_| true,
        );
        assert!(!hit_missed);
        assert_eq!(missed_reads, 1 + 2 + 64 + 64);

        let mut missed_stop_reads = 0usize;
        let mut missed_ticks = 0usize;
        let hit_missed_stop = s.has_clause_blocker(
            c.body(),
            c.head(),
            Lit::x(g2),
            Lit::x(w2),
            &missed,
            16,
            &mut missed_stop_reads,
            |r| {
                missed_ticks += 1;
                *r = 0;
                false
            },
        );
        assert!(!hit_missed_stop);
        assert_eq!(missed_ticks, 1);

        // Now add a live unprocessed clause D: P -> Q v G1 subsuming C's weakened head.
        s.add(Clause::new(vec![Lit::x(p)], vec![Lit::x(q), Lit::x(g1)]));
        let mut reads_hit = 0usize;
        let hit2 = s.has_clause_blocker(
            c.body(),
            c.head(),
            Lit::x(g2),
            Lit::x(w2),
            &[g1],
            16,
            &mut reads_hit,
            |_| true,
        );
        assert!(hit2, "live unprocessed D: P -> Q v G1 must block C");
        assert!(reads_hit >= 1);
    }

    #[test]
    fn rooted_subsumed_store_index_and_from_root_provenance() {
        use super::super::dl_rules::{DlRun, Meter};
        use super::super::saturate::{Concl, Sink};

        // Packing `body_len`, `head_len`, and `from_root` into existing padding must add
        // zero bytes to either hot table struct.
        assert_eq!(std::mem::size_of::<Cand>(), 16);
        assert_eq!(std::mem::size_of::<Stored>(), 64);

        struct DummySink<'a> {
            run: &'a DlRun,
            go: bool,
        }
        impl Sink for DummySink<'_> {
            fn send(&mut self, _: Ex, _: Concl) {}
            fn me(&mut self, _: Concl) {}
            fn dl(&self) -> &DlRun {
                self.run
            }
            fn go_on(&self) -> bool {
                self.go
            }
        }

        let run = DlRun::default();
        let mut sink = DummySink {
            run: &run,
            go: true,
        };
        let meter = Meter::checks();

        let (a, b, c, d) = (Lit::x(1), Lit::x(2), Lit::x(3), Lit::x(4));
        let mut store = Store::default();
        // Store a local multi-head clause `→ a ∨ b` and a local unit `→ c`.
        assert!(store.add_parts_admitted_with_fact(
            vec![],
            vec![a, b],
            false,
            false,
            None,
            &mut sink
        ));
        assert!(store.add_parts_admitted_with_fact(vec![], vec![c], false, false, None, &mut sink));
        assert!(!store.clauses[0].from_root);
        assert_eq!(store.clauses.len(), 2);

        // Re-delivering `→ a ∨ b` with `from_root = true` upgrades provenance in place
        // without allocating a duplicate stored clause.
        assert!(store.add_parts_admitted_with_fact(
            vec![],
            vec![a, b],
            false,
            true,
            None,
            &mut sink
        ));
        assert!(store.clauses[0].from_root);
        assert_eq!(store.clauses.len(), 2);

        // Query `d → a ∨ b ∨ c`: the unit `→ c` fails `ok` (requires `from_root`), so
        // `subsumed_where_with` must fall through to `by_last` and hit `→ a ∨ b`.
        let q_body = [d];
        let q_head = [a, b, c];
        let sig = q_body
            .iter()
            .chain(&q_head)
            .fold(0u64, |acc, l| acc | l.sig_bit());
        let (hit, reads) = store
            .subsumed_where_with(&q_body, &q_head, sig, &meter, &sink, |s, _, _, _| {
                Some(s.from_root)
            })
            .expect("meter continues");
        assert!(hit);
        assert!(reads >= 1);

        // If `ok` also rejects `from_root`, no subsumer matches.
        let (miss, _) = store
            .subsumed_where_with(&q_body, &q_head, sig, &meter, &sink, |_, _, _, _| {
                Some(false)
            })
            .expect("meter continues");
        assert!(!miss);

        // Empty-head contradiction returns `reads == 1` identically with or without anchors.
        for anchored in [false, true] {
            with_anchor_contradictions(anchored, || {
                let mut s2 = Store::default();
                assert!(s2.add(Clause::new(vec![d], vec![])).is_some());
                let (h, r) = s2
                    .subsumed_where_with(&q_body, &q_head, sig, &meter, &sink, |_, _, _, _| {
                        Some(true)
                    })
                    .expect("meter continues");
                assert!(h);
                assert_eq!(r, 1, "anchored={anchored}");
            });
        }

        // Stopping on a refusing sink terminates the scan with `None`.
        let mut s_big = Store::default();
        for i in 10..(10 + super::super::dl_rules::METER_CHECK as Ex * 2) {
            assert!(
                s_big
                    .add(Clause::new(vec![Lit::x(i)], vec![a, b]))
                    .is_some()
            );
        }
        let stop_sink = DummySink {
            run: &run,
            go: false,
        };
        let stop_meter = Meter::checks();
        assert_eq!(
            s_big.subsumed_where_with(
                &[],
                &[a, b],
                a.sig_bit() | b.sig_bit(),
                &stop_meter,
                &stop_sink,
                |_, _, _, _| Some(false)
            ),
            None
        );
    }

    #[test]
    fn rooted_subsumed_meters_wide_subset_comparison_and_skips_rechecking_rejected_unit() {
        use super::super::dl_rules::{DlRun, METER_CHECK, Meter};
        use super::super::saturate::{Concl, Sink};

        struct CountSink<'a> {
            run: &'a DlRun,
            go: bool,
            reads: std::cell::Cell<usize>,
            polls: std::cell::Cell<usize>,
        }
        impl Sink for CountSink<'_> {
            fn send(&mut self, _: Ex, _: Concl) {}
            fn me(&mut self, _: Concl) {}
            fn dl(&self) -> &DlRun {
                self.run
            }
            fn meter_reads(&self) -> Option<&std::cell::Cell<usize>> {
                Some(&self.reads)
            }
            fn go_on(&self) -> bool {
                self.polls.set(self.polls.get() + 1);
                self.go
            }
        }

        let run = DlRun::default();
        // Wide query body `[Lit::x(1) ..= Lit::x(N)]` matched against a sparse stored clause
        // whose single body literal matches at the very end, with a two-literal head so it
        // bypasses the unit fast path.
        let n = METER_CHECK * 4;
        let last_b = Lit::x(n as Ex);
        let h1 = Lit::x((n + 1) as Ex);
        let h2 = Lit::x((n + 2) as Ex);
        let mut store = Store::default();
        assert!(store.add(Clause::new(vec![last_b], vec![h1, h2])).is_some());

        let mut q_body: Vec<Lit> = (1..=(n as Ex)).map(Lit::x).collect();
        q_body.sort_unstable();
        let mut q_head = vec![h1, h2];
        q_head.sort_unstable();
        let sig = q_body
            .iter()
            .chain(&q_head)
            .fold(0u64, |acc, l| acc | l.sig_bit());

        // 1. Cancellation during the wide subset merge must poll within `METER_CHECK` and stop.
        let stop_sink = CountSink {
            run: &run,
            go: false,
            reads: Default::default(),
            polls: Default::default(),
        };
        let stop_meter = Meter::checks();
        assert_eq!(
            store.subsumed_where_with(
                &q_body,
                &q_head,
                sig,
                &stop_meter,
                &stop_sink,
                |_, _, _, _| Some(true),
            ),
            None,
            "wide subset comparison must poll meter and stop during the merge"
        );
        assert!(stop_sink.polls.get() >= 1);

        // 2. When the comparison completes, `*reads` must account for the actual query-side
        //    steps performed, not only `s.c.body().len() + s.c.head().len()`.
        let ok_sink = CountSink {
            run: &run,
            go: true,
            reads: Default::default(),
            polls: Default::default(),
        };
        let ok_meter = Meter::checks();
        let (hit, reads) = store
            .subsumed_where_with(&q_body, &q_head, sig, &ok_meter, &ok_sink, |_, _, _, _| {
                Some(true)
            })
            .expect("meter continues");
        assert!(hit);
        assert!(
            reads >= n,
            "completed wide subset hit must bill at least {n} reads, got {reads}"
        );
        assert!(
            ok_sink.polls.get() >= 3,
            "wide subset merge must poll at METER_CHECK cadence, got {} polls",
            ok_sink.polls.get()
        );

        // 3. A live unit rejected by `ok` in the unit fast path must not be re-checked or
        //    traverse its retired `by_last` bucket in the reverse `by_last` loop. Put `u_a`
        //    as the largest head literal so the reverse `by_last` loop reaches `by_last[u_a]`
        //    before hitting `→ u_b ∨ u_c` in `by_last[u_c]`.
        let (u_b, u_c, u_a) = (Lit::x(1), Lit::x(2), Lit::x(3));
        let wide_unit = METER_CHECK * 2 + 64;
        let mut s_unit = Store::default();
        for i in 10..(10 + wide_unit as Ex) {
            assert!(
                s_unit
                    .add(Clause::new(vec![Lit::x(i)], vec![u_a]))
                    .is_some()
            );
        }
        assert!(s_unit.add(Clause::new(vec![], vec![u_a])).is_some());
        assert!(s_unit.add(Clause::new(vec![], vec![u_b, u_c])).is_some());
        let u_bucket = &s_unit.by_last[&u_a];
        assert_eq!(u_bucket.len(), wide_unit + 1);
        assert!(
            u_bucket[..wide_unit]
                .iter()
                .all(|prev| s_unit.is_dead(prev.id as usize)),
            "live unit in by_last[u_a] must have retired all earlier entries"
        );
        let mut u_head = vec![u_b, u_c, u_a];
        u_head.sort_unstable();
        let u_sig = u_a.sig_bit() | u_b.sig_bit() | u_c.sig_bit() | Lit::x(10).sig_bit();
        let u_sink = CountSink {
            run: &run,
            go: false,
            reads: Default::default(),
            polls: Default::default(),
        };
        let u_meter = Meter::checks();
        let mut unit_checks = 0usize;
        let (u_hit, u_reads) = s_unit
            .subsumed_where_with(
                &[Lit::x(10)],
                &u_head,
                u_sig,
                &u_meter,
                &u_sink,
                |s, _, _, _| {
                    if s.c.body().is_empty() && s.c.head() == [u_a] {
                        unit_checks += 1;
                        return Some(false);
                    }
                    Some(true)
                },
            )
            .expect("rejected-unit fast path must skip wide retired bucket without polling");
        assert!(u_hit);
        assert_eq!(
            unit_checks, 1,
            "rejected live unit must not be checked a second time in by_last"
        );
        assert!(
            u_reads < 32 && u_sink.reads.get() < 32,
            "rejected-unit fast path must avoid bucket traversal, got {u_reads} reads ({} metered)",
            u_sink.reads.get()
        );
        assert_eq!(u_sink.polls.get(), 0);
    }

    #[test]
    fn from_root_provenance_upgrade_is_bounded_for_exact_and_strict_subsumers() {
        use super::super::dl_rules::{DlRun, METER_CHECK};
        use super::super::saturate::{Concl, Sink};

        struct BoundSink<'a> {
            run: &'a DlRun,
            go: bool,
            reads: std::cell::Cell<usize>,
            polls: std::cell::Cell<usize>,
        }
        impl Sink for BoundSink<'_> {
            fn send(&mut self, _: Ex, _: Concl) {}
            fn me(&mut self, _: Concl) {}
            fn dl(&self) -> &DlRun {
                self.run
            }
            fn meter_reads(&self) -> Option<&std::cell::Cell<usize>> {
                Some(&self.reads)
            }
            fn go_on(&self) -> bool {
                self.polls.set(self.polls.get() + 1);
                self.go
            }
        }

        let run = DlRun::default();
        let (a, b) = (Lit::x(1), Lit::x(2));
        let wide = METER_CHECK * 2 + 64;

        // 1. Exact live duplicate at the bottom of a wide `by_last[b]` bucket: a refusing
        //    sink must stop the lookup and mark the store interrupted without upgrading.
        let mut s_exact = Store::default();
        assert!(s_exact.add(Clause::new(vec![], vec![a, b])).is_some());
        for i in 10..(10 + wide as Ex) {
            assert!(s_exact.add(Clause::new(vec![Lit::x(i)], vec![b])).is_some());
        }
        let clauses_before = s_exact.clauses.len();
        let mut stop_sink = BoundSink {
            run: &run,
            go: false,
            reads: Default::default(),
            polls: Default::default(),
        };
        assert!(
            !s_exact.add_parts_admitted_with_fact(
                vec![],
                vec![a, b],
                false,
                true,
                None,
                &mut stop_sink,
            ),
            "refusing sink must stop wide exact-match provenance lookup"
        );
        assert!(s_exact.interrupted);
        assert!(!s_exact.clauses[0].from_root);
        assert!(stop_sink.polls.get() >= 1);

        // With a continuing sink, the exact live match upgrades in place without allocating.
        s_exact.interrupted = false;
        let mut ok_sink = BoundSink {
            run: &run,
            go: true,
            reads: Default::default(),
            polls: Default::default(),
        };
        assert!(s_exact.add_parts_admitted_with_fact(
            vec![],
            vec![a, b],
            false,
            true,
            None,
            &mut ok_sink,
        ));
        assert!(!s_exact.interrupted);
        assert!(s_exact.clauses[0].from_root);
        assert_eq!(s_exact.clauses.len(), clauses_before);

        // 2. Strict live subsumer `→ a` beside a wide `by_last[b]` bucket: delivering
        //    `→ a ∨ b` with `is_from_root = true` must stop on `→ a` without scanning
        //    `by_last[b]` and must not upgrade `→ a`'s `from_root` flag.
        let mut s_strict = Store::default();
        assert!(s_strict.add(Clause::new(vec![], vec![a])).is_some());
        for i in 10..(10 + wide as Ex) {
            assert!(
                s_strict
                    .add(Clause::new(vec![Lit::x(i)], vec![b]))
                    .is_some()
            );
        }
        assert!(
            s_strict.by_last[&b].iter().all(|e| {
                let c = &s_strict.clauses[e.id as usize];
                s_strict.is_dead(e.id as usize) || !c.c.body().is_empty() || c.c.head() != [a, b]
            }),
            "strict live subsumer must preclude any live exact duplicate"
        );
        let strict_before = s_strict.clauses.len();
        let mut strict_sink = BoundSink {
            run: &run,
            go: false,
            reads: Default::default(),
            polls: Default::default(),
        };
        assert!(
            s_strict.add_parts_admitted_with_fact(
                vec![],
                vec![a, b],
                false,
                true,
                None,
                &mut strict_sink,
            ),
            "strict subsumer `→ a` must return before touching wide `by_last[b]`"
        );
        assert!(!s_strict.interrupted);
        assert!(!s_strict.clauses[0].from_root);
        assert_eq!(s_strict.clauses.len(), strict_before);
        assert!(
            strict_sink.reads.get() >= 1 && strict_sink.reads.get() < 32,
            "expected bounded metered hit on strict subsumer, got {} reads",
            strict_sink.reads.get()
        );
        assert_eq!(strict_sink.polls.get(), 0);

        // 3. Wide-head exact match upgrades in place by constant-time head-length equality,
        //    while a strictly wider delivery leaves the stored subsumer unupgraded.
        let wide_head: Vec<Lit> = (1..=(METER_CHECK as Ex * 2)).map(Lit::x).collect();
        let mut wider_head = wide_head.clone();
        wider_head.push(Lit::x((METER_CHECK * 2 + 1) as Ex));
        let mut s_wide = Store::default();
        assert!(s_wide.add(Clause::new(vec![], wide_head.clone())).is_some());
        let mut wide_sink = BoundSink {
            run: &run,
            go: true,
            reads: Default::default(),
            polls: Default::default(),
        };
        assert!(s_wide.add_parts_admitted_with_fact(
            vec![],
            wider_head,
            false,
            true,
            None,
            &mut wide_sink,
        ));
        assert!(!s_wide.clauses[0].from_root);
        assert_eq!(s_wide.clauses.len(), 1);
        assert!(s_wide.add_parts_admitted_with_fact(
            vec![],
            wide_head,
            false,
            true,
            None,
            &mut wide_sink,
        ));
        assert!(s_wide.clauses[0].from_root);
        assert_eq!(s_wide.clauses.len(), 1);
    }

    #[test]
    fn bucket_loop_metering_keeps_nested_comparisons_within_meter_check() {
        use super::super::dl_rules::{DlRun, METER_CHECK, Meter};
        use super::super::saturate::{Concl, Sink};

        struct CadenceSink<'a> {
            run: &'a DlRun,
            go: bool,
            reads: std::cell::Cell<usize>,
            polls: std::cell::Cell<usize>,
        }
        impl Sink for CadenceSink<'_> {
            fn send(&mut self, _: Ex, _: Concl) {}
            fn me(&mut self, _: Concl) {}
            fn dl(&self) -> &DlRun {
                self.run
            }
            fn meter_reads(&self) -> Option<&std::cell::Cell<usize>> {
                Some(&self.reads)
            }
            fn go_on(&self) -> bool {
                self.polls.set(self.polls.get() + 1);
                self.go
            }
        }

        let run = DlRun::default();
        let body_len = METER_CHECK - 4;
        let q_body: Vec<Lit> = (1..=(body_len as Ex)).map(Lit::x).collect();
        let (h1, h2) = (Lit::x(5000), Lit::x(5001));
        let q_head = [h1, h2];
        let sig = q_body
            .iter()
            .chain(&q_head)
            .fold(0u64, |acc, l| acc | l.sig_bit());

        // Populate `by_last[h2]` with `METER_CHECK` entries: oldest matches at the end of
        // `q_body`, middle entries have 3-literal heads (filtered out by `may_subsume_len`),
        // and newest matches immediately on `q_body[0]`.
        let mut store = Store::default();
        assert!(
            store
                .add(Clause::new(vec![Lit::x(body_len as Ex)], vec![h2]))
                .is_some()
        );
        for i in 0..(METER_CHECK - 2) {
            assert!(
                store
                    .add(Clause::new(
                        vec![],
                        vec![Lit::x(2000 + i as Ex), Lit::x(3500 + i as Ex), h2],
                    ))
                    .is_some()
            );
        }
        assert!(store.add(Clause::new(vec![Lit::x(1)], vec![h2])).is_some());
        assert_eq!(store.by_last[&h2].len(), METER_CHECK);

        // 1. An immediate hit on the newest entry must not be stopped by upfront span
        //    reservation when `go_on()` refuses.
        let stop_sink = CadenceSink {
            run: &run,
            go: false,
            reads: Default::default(),
            polls: Default::default(),
        };
        let stop_meter = Meter::checks();
        let (early_hit, early_reads) = store
            .subsumed_where_with(
                &q_body,
                &q_head,
                sig,
                &stop_meter,
                &stop_sink,
                |_, _, _, _| Some(true),
            )
            .expect("newest entry hit must not trigger an upfront span poll");
        assert!(early_hit);
        assert!(early_reads < 32);
        assert_eq!(stop_sink.polls.get(), 0);

        // 2. Rejecting the newest entry and scanning through the bucket to the oldest entry
        //    must poll at every `METER_CHECK` reads rather than leaving unread span entries
        //    unaccounted after an early poll.
        let ok_sink = CadenceSink {
            run: &run,
            go: true,
            reads: Default::default(),
            polls: Default::default(),
        };
        let ok_meter = Meter::checks();
        let mut first = None;
        let mut last = None;
        let (hit, total_reads) = store
            .subsumed_where_with(
                &q_body,
                &q_head,
                sig,
                &ok_meter,
                &ok_sink,
                |s, _, _, reads| {
                    if s.c.body() == [Lit::x(1)] {
                        first = Some((ok_sink.polls.get(), *reads));
                        return Some(false);
                    }
                    last = Some((ok_sink.polls.get(), *reads));
                    Some(true)
                },
            )
            .expect("meter continues");
        assert!(hit);
        let (polls_first, reads_first) = first.expect("newest entry visited");
        let (polls_last, reads_last) = last.expect("oldest entry visited");
        assert_eq!(polls_first, 0, "newest entry must not poll prematurely");
        assert!(reads_first < 32);
        assert!(
            reads_last - reads_first >= METER_CHECK * 2 - 16,
            "expected ~2*METER_CHECK reads between first and last check, got {}",
            reads_last - reads_first
        );
        assert!(
            polls_last >= 2 && polls_last >= total_reads / METER_CHECK,
            "nested comparisons and bucket entries must stay within METER_CHECK cadence \
             (total_reads={total_reads}, polls_last={polls_last})"
        );

        // 3. `subsumer_empty_body_metered` likewise debits entries as visited rather than
        //    reserving a whole span before hitting an exact match at the tail of `by_last[b]`.
        let (a, b) = (Lit::x(1), Lit::x(2));
        let mut s_empty = Store::default();
        for i in 10..(10 + (METER_CHECK - 1) as Ex) {
            assert!(s_empty.add(Clause::new(vec![Lit::x(i)], vec![b])).is_some());
        }
        assert!(s_empty.add(Clause::new(vec![], vec![a, b])).is_some());
        let newest_id = s_empty.clauses.len() - 1;
        let mut empty_sink = CadenceSink {
            run: &run,
            go: false,
            reads: Default::default(),
            polls: Default::default(),
        };
        assert!(
            s_empty.add_parts_admitted_with_fact(
                vec![],
                vec![a, b],
                false,
                true,
                None,
                &mut empty_sink,
            ),
            "newest exact-match hit in `subsumer_empty_body_metered` must not poll upfront"
        );
        assert!(!s_empty.interrupted);
        assert!(s_empty.clauses[newest_id].from_root);
        assert_eq!(empty_sink.polls.get(), 0);
        assert!(empty_sink.reads.get() < 32);
    }
}
