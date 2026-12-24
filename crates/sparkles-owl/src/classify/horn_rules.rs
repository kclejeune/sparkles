//! The rules of Tier H (roadmap item 603): Kazakov's consequence-driven calculus for
//! Horn-SHIQ (*Consequence-Driven Reasoning for Horn SHIQ Ontologies*, IJCAI 2009, Table
//! 3) over the saturation's contexts, with self restrictions, role disjointness and
//! asymmetry beside it.
//!
//! A context's root stands for the conjunction M of the paper. I1, I2 and R1 are the EL
//! rules of initialization, told subsumers and conjunctions, R2 is the propagation of ⊥
//! over backward links, and R4 is the propagation of negative existentials over backward
//! links, which `∀S.A` joins as the pair `(S⁻, A)`. The rules here are the rest.
//!
//! * R3: a context with `∀S.A` and a successor N by a role under S links to the successor
//!   whose conjunction is N's with the fillers of every universal on a superrole of the
//!   role, which the saturation creates when the index has no context for it.
//! * R5: a context with `≤1 S.B` and two successors by roles under S that hold B links by
//!   each role to the successor of the two conjunctions together. A successor tells its
//!   predecessors the at-most fillers it holds (`SuccIn`).
//! * R6: a context N with `≤1 S.B`, a predecessor M by a role under S⁻ that holds B and a
//!   successor by a role R under S that holds B: the successor is M's instance, so M
//!   takes the successor's conjunction and a link by R⁻ to N. A predecessor tells its
//!   successors the at-most fillers it holds (`PredIn`).
//!
//! A loop by S, from `ObjectHasSelf` or a reflexive role, is a successor that is the
//! instance itself, and the rules treat it so. A loop by S is one by S⁻ too. Two roles
//! that a merge or a loop puts between one pair of elements are checked against the
//! disjoint and asymmetric roles.
//!
//! Every rule reads only its own context's state and sends conclusions to itself or to
//! the contexts it links to, as section 2 of the lane plan requires: a backward link is
//! used only to send a conclusion to its source, and two links into one context are never
//! composed.

use super::horn::{DOWN_BIT, Defer, HornIx, is_down, is_zig, token, token_key, zig_token};
use super::index::{BOTTOM, Ex, Index, Node, Role, TOP};
use super::saturate::{Concl, Out, Sink, Small, State, role_sub_sup, sort_expression_ids};
use rustc_hash::{FxHashMap, FxHashSet};

/// Per-context dominance tracking for runs without individuals (`HornIx::dominate`).
/// Boxed lazily on [`HornSt`] so ABox / OBO contexts pay 8 bytes for the optional box.
#[derive(Clone, Default)]
pub struct DomSt {
    /// the successors that no other successor dominates, in a run without individuals
    /// (item 710)
    pub live: Vec<(Role, Ex)>,
    /// One rejection signature per live target. The target owns the exact key.
    pub signatures: Vec<u64>,
    /// the successors that another successor dominates, which R3, R5 and R6 pass over
    pub dominated: Small<(Role, Ex)>,
    /// the successors of `succ` that `live` and `dominated` sort, from the first
    pub sorted: usize,
    /// `(M, N)`: R6 sent the predecessor M the core of the successor N, in a run that
    /// passes over dominated successors
    pub told: Small<(Ex, Ex)>,
}

impl DomSt {
    pub fn bytes(&self) -> usize {
        std::mem::size_of::<DomSt>()
            + self.live.capacity() * 8
            + self.signatures.capacity() * 8
            + self.dominated.exact_bytes()
            + self.told.bytes()
    }
}

/// What a context keeps for the Horn rules.
#[derive(Clone)]
pub struct HornSt {
    /// the successors, by role and context
    pub succ: Small<(Role, Ex)>,
    /// the universals `∀S.A` among the subsumers (impure universals only when holder
    /// blocks are enabled)
    pub alls: Vec<(Role, Ex)>,
    /// append-only log of block-bearing holders derived by this context (deduplicated
    /// because each holder is pushed at most once when `st.subs.insert(d)` succeeds)
    pub holders: Vec<Ex>,
    /// the roles of the universals (from both `alls` and `holders`), each once
    pub all_roles: Vec<Role>,
    /// the at-most restrictions `≤1 S.B` among the subsumers
    pub atmost: Vec<(Role, Ex)>,
    /// `(N, B)`: the successor N holds the at-most filler B
    pub succ_in: Small<(Ex, Ex)>,
    /// `(M, B)`: the predecessor M holds the at-most filler B
    pub pred_in: Small<(Ex, Ex)>,
    /// the at-most fillers among the subsumers, `owl:Thing` aside
    pub fills: Vec<Ex>,
    /// the successors that R3 has still to extend, which [`flush`] does at the end of
    /// the context's activation
    pub pending: Vec<(Role, Ex)>,
    /// whether a universal came since the last [`flush`], which then extends every
    /// successor
    pub dirty: bool,
    /// the at-most restrictions whose successors R5 has still to merge, which [`flush`]
    /// does at the end of the context's activation
    pub merges: Vec<(Role, Ex)>,
    /// the context has at most one instance (F24, "The Horn rules with individuals")
    pub singular: bool,
    /// an at-most restriction of a singular successor counts the context, which makes it
    /// a witness when it is not real
    pub counted: bool,
    /// first causal parent that marked this context real (`REAL_NONE`, `REAL_ROOT`, or a
    /// parent context id), packed alongside the flags above for incremental Horn
    /// invalidation with individuals (roadmap item 753)
    pub real_parent: Ex,
    /// the predecessors that are real
    pub real_preds: Small<Ex>,
    /// the contexts that stand for the same element, which take what this one holds
    pub same: Small<Ex>,
    /// the predecessors told that this context is singular
    pub told_singular: Small<Ex>,
    /// lazily allocated dominance state (only populated when `HornIx::dominate` is true)
    pub dom: Option<Box<DomSt>>,
    /// the prefixes of `alls` and `holders` already flushed to the first `flushed_succ`
    /// entries of `succ`. Eager terminologies skip roles unaffected by new universals.
    /// Real satisfiable contexts use the same prefixes for nominal successors.
    pub flushed_alls: u32,
    pub flushed_holders: u32,
    pub flushed_succ: u32,
    /// whether a flush of a run that defers the states of the automata left a state out
    /// of a successor's conjunction, so that a world, whose rules defer none, extends the
    /// context's successors again ([`undefer`])
    pub lazy: bool,
}

impl Default for HornSt {
    fn default() -> Self {
        Self {
            succ: Small::default(),
            alls: Vec::new(),
            holders: Vec::new(),
            all_roles: Vec::new(),
            atmost: Vec::new(),
            succ_in: Small::default(),
            pred_in: Small::default(),
            fills: Vec::new(),
            pending: Vec::new(),
            dirty: false,
            merges: Vec::new(),
            singular: false,
            counted: false,
            real_parent: super::saturate::REAL_NONE,
            real_preds: Small::default(),
            same: Small::default(),
            told_singular: Small::default(),
            dom: None,
            flushed_alls: 0,
            flushed_holders: 0,
            flushed_succ: 0,
            lazy: false,
        }
    }
}

impl HornSt {
    pub fn bytes(&self) -> usize {
        self.succ.bytes()
            + self.alls.capacity() * 8
            + self.holders.capacity() * 4
            + self.all_roles.capacity() * 4
            + self.atmost.capacity() * 8
            + self.succ_in.bytes()
            + self.pred_in.bytes()
            + self.fills.capacity() * 4
            + self.pending.capacity() * 8
            + self.merges.capacity() * 8
            + self.real_preds.bytes()
            + self.same.bytes()
            + self.told_singular.bytes()
            + self.dom.as_deref().map_or(0, DomSt::bytes)
    }

    /// Whether the context has no pending R3 extension or R5 merge waiting for [`flush`].
    pub fn is_idle(&self) -> bool {
        !self.dirty && self.pending.is_empty() && self.merges.is_empty()
    }

    /// Forgets which successors dominate which, which [`sync`] finds again from the
    /// successors in their order, for a state whose context ids change.
    pub fn forget_dominance(&mut self) {
        if let Some(d) = self.dom.as_deref_mut() {
            d.live = Vec::new();
            d.signatures = Vec::new();
            d.dominated = Small::default();
            d.sorted = 0;
        }
        self.flushed_alls = 0;
        self.flushed_holders = 0;
        self.flushed_succ = 0;
    }
}

/// A successor that an at-most restriction counts: a link, or a loop, which makes the
/// instance its own successor.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Member {
    Link(Role, Ex),
    Loop(Role),
}

/// Whether a context with an instance tells a successor linked by `r` that it is real
/// (`RealBack`). R7 reads it at the successor only of a predecessor that an at-most
/// restriction counts, which a link by a role that [`HornIx::uncounted`] lists never is,
/// at the successor or at a context that stands for the same element and takes the link
/// by the same role (roadmap item 1025).
#[inline]
pub fn real_back_along(ix: &Index, r: Role) -> bool {
    ix.horn.as_ref().is_none_or(|h| h.counts_back(r))
}

/// The at-most restrictions that `owl:Thing` holds directly on the index (level 5).
#[inline]
fn top_atmost(ix: &Index) -> &[(Role, Ex)] {
    ix.horn.as_ref().map_or(&[], |h| &h.top_atmost)
}

/// Whether the context holds any at-most restriction, either from `owl:Thing` on the
/// index or on its own Horn state.
#[inline]
fn has_atmost(ix: &Index, st: &State) -> bool {
    !top_atmost(ix).is_empty() || st.extra.as_ref().is_some_and(|x| !x.horn.atmost.is_empty())
}

/// The at-most restriction at `i`, reading `owl:Thing`'s restrictions from the index
/// before the context's own list. The rules that change the context while they read the
/// list take its entries one at a time.
#[inline]
fn atmost_at(ix: &Index, st: &State, i: usize) -> Option<(Role, Ex)> {
    let top = top_atmost(ix);
    if i < top.len() {
        return Some(top[i]);
    }
    st.extra
        .as_ref()
        .and_then(|x| x.horn.atmost.get(i - top.len()).copied())
}

#[cfg(test)]
thread_local! {
    static R4_BACK_VISITS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
fn reset_r4_back_visits() {
    R4_BACK_VISITS.with(|c| c.set(0));
}

#[cfg(test)]
fn r4_back_visits() -> usize {
    R4_BACK_VISITS.with(std::cell::Cell::get)
}

/// Whether `back` already holds a backward link from `n` under `inv_s`, polling
/// `out.go_on()` every [`POLL`] scanned entries. Returns `None` if the run stopped.
#[inline]
fn back_has_poll<S: Sink>(
    roles: &super::index::Roles,
    back: &[(Role, Small<Ex>)],
    n: Ex,
    inv_s: Role,
    work: &mut usize,
    out: &S,
) -> Option<bool> {
    for (r_back, srcs) in back {
        *work += 1;
        #[cfg(test)]
        R4_BACK_VISITS.with(|c| c.set(c.get() + 1));
        if (*work).is_multiple_of(POLL) && !out.go_on() {
            return None;
        }
        if roles.sub(*r_back, inv_s) && srcs.contains(&n) {
            return Some(true);
        }
    }
    Some(false)
}

/// Whether R4 already sends the non-nominal filler `a` of a universal on `s` from this
/// satisfiable context to `n` through a backward link from `n` under `s⁻`, polling
/// `out.go_on()` across the backward-role bucket scan. Returns `None` if the run stopped.
#[inline]
fn r4_covers_poll<S: Sink>(
    ix: &Index,
    back: &[(Role, Small<Ex>)],
    s: Role,
    a: Ex,
    n: Ex,
    work: &mut usize,
    out: &S,
) -> Option<bool> {
    if back.is_empty() || matches!(ix.head(a).node, Node::Nominal(_)) {
        return Some(false);
    }
    match ix.roles.inv(s) {
        Some(inv_s) => back_has_poll(&ix.roles, back, n, inv_s, work, out),
        None => Some(false),
    }
}

/// Whether a context with the Horn state `h` passes over a link by `r` to `n` that the
/// Horn rules give it, because it links to `n` by a subrole of `r` already
/// (item 1025). [`succ`] asks it for a context of few successors, and the
/// search for witnesses for any, since a context may have passed over the link while it
/// had few.
pub fn covered(ix: &Index, h: &HornSt, r: Role, n: Ex) -> bool {
    let roles = &ix.roles;
    // the rules at `n` read a backward link through the inverse of its role, so the
    // subrole's link stands for the other only when its inverse is under the other's
    let inverse = |r2: Role| match roles.inv(r) {
        None => true,
        Some(i) => roles.inv(r2).is_some_and(|i2| roles.sub(i2, i)),
    };
    h.succ
        .list
        .iter()
        .any(|&(r2, n2)| n2 == n && r2 != r && roles.sub(r2, r) && inverse(r2))
}

/// The successors past which a context keeps every link the Horn rules give it, so
/// that the search of [`covered`] for each link costs at most this many comparisons.
const COVERED_MOST: usize = 16;

fn hs(st: &mut State) -> &mut HornSt {
    &mut st.extra().horn
}

fn held_succ(st: &State, n: Ex, b: Ex) -> bool {
    b == TOP
        || st
            .extra
            .as_ref()
            .is_some_and(|x| x.horn.succ_in.contains(&(n, b)))
}

fn held_pred(st: &State, m: Ex, b: Ex) -> bool {
    b == TOP
        || st
            .extra
            .as_ref()
            .is_some_and(|x| x.horn.pred_in.contains(&(m, b)))
}

fn held_own(st: &State, b: Ex) -> bool {
    b == TOP || st.subs.contains(&b)
}

/// Whether the run passes over dominated successors: a run of the Horn rules without
/// individuals, universal roles or functional data roles, whose contexts derive what their
/// cores and successors give (F24, "The Horn rules", item 710).
#[inline]
fn dominates(ix: &Index) -> bool {
    ix.horn.as_ref().is_some_and(|h| h.dominate)
}

/// Carry one counter across nested scans so short runs also count towards a poll.
fn scan_step(work: &mut usize, out: &impl Sink) -> bool {
    *work = work.wrapping_add(1);
    !work.is_multiple_of(POLL) || out.go_on()
}

/// Whether the sorted `a` is a subset of the sorted `b`, or none on cancellation.
fn subset(a: &[Ex], b: &[Ex], work: &mut usize, out: &impl Sink) -> Option<bool> {
    if a.len() > b.len() {
        return Some(false);
    }
    let mut j = 0;
    for &x in a {
        if !scan_step(work, out) {
            return None;
        }
        while j < b.len() && b[j] < x {
            if !scan_step(work, out) {
                return None;
            }
            j += 1;
        }
        if j == b.len() || b[j] != x {
            return Some(false);
        }
        j += 1;
    }
    Some(true)
}

/// Sorts the successors that came since the last call into those that another successor
/// dominates and those that no other does (item 710). A successor by `r'` in `n'`
/// dominates one by `r` in `n` when `r'` is under `r` and the core of `n` is part of that
/// of `n'`: every rule that reads the second derives from the first what it would derive
/// from the second, or more. A successor that a new one dominates leaves `live`, and one
/// that a successor in `live` dominates when it comes goes to `dominated` at once.
#[inline(always)]
fn sync<S: Sink>(ix: &Index, st: &mut State, out: &mut S) {
    out.horn_sync(ix, st);
}

// SAFETY: `.text.sparkles_sat` is a valid Linux ELF executable `.text.*` input section;
// only the hot `Out` specialization enters it so cold `Sink` edits stay in ordinary `.text`.
#[cfg_attr(target_os = "linux", unsafe(link_section = ".text.sparkles_sat"))]
pub(super) fn sync_sat(ix: &Index, st: &mut State, out: &mut Out<'_, '_>) {
    sync_body(ix, st, out);
}

pub(super) fn sync_cold<S: Sink>(ix: &Index, st: &mut State, out: &mut S) {
    sync_body(ix, st, out);
}

#[inline(always)]
fn sync_body<S: Sink>(ix: &Index, st: &mut State, out: &mut S) {
    if !dominates(ix) {
        return;
    }
    let Some(x) = st.extra.as_mut() else { return };
    let h = &mut x.horn;
    let cur_sorted = h.dom.as_deref().map_or(0, |d| d.sorted);
    if cur_sorted == h.succ.list.len() {
        return;
    }
    if h.dom.is_none() && !out.admit_data(std::mem::size_of::<DomSt>()) {
        return;
    }
    let d = h.dom.get_or_insert_with(Box::default);
    let mut scratch = Scratch::new(out);
    let mut candidate = Core::default();
    let mut other = Core::default();
    let mut stack = Vec::new();
    let mut work = 0;
    'successor: while d.sorted < h.succ.list.len() {
        if d.sorted.is_multiple_of(POLL) && !scratch.out.go_on() {
            return;
        }
        let (r, n) = h.succ.list[d.sorted];
        if !candidate.resolve(ix, n, &mut stack, &mut scratch) {
            return;
        }
        let mut sig = 0;
        for chunk in candidate.get(scratch.out).chunks(POLL) {
            sig |= signature(chunk);
            if chunk.len() == POLL && !scratch.out.go_on() {
                return;
            }
        }
        if d.live.len() < LIVE_MOST {
            // Roles and signatures reject most pairs without resolving a key.
            for (&(r2, n2), &sig2) in d.live.iter().zip(&d.signatures) {
                if !scan_step(&mut work, scratch.out) {
                    return;
                }
                if sig & !sig2 != 0 || !ix.roles.sub(r2, r) {
                    continue;
                }
                if !other.resolve(ix, n2, &mut stack, &mut scratch) {
                    return;
                }
                let out = &mut *scratch.out;
                match subset(candidate.get(out), other.get(out), &mut work, out) {
                    None => return,
                    Some(false) => continue,
                    Some(true) => {
                        if !d.dominated.insert_admitted((r, n), out) {
                            return;
                        }
                        d.sorted += 1;
                        continue 'successor;
                    }
                }
            }
            let mut remove = [0u64; LIVE_MOST / 64];
            for (i, (&(r2, n2), &sig2)) in d.live.iter().zip(&d.signatures).enumerate() {
                if !scan_step(&mut work, scratch.out) {
                    return;
                }
                if sig2 & !sig != 0 || !ix.roles.sub(r, r2) {
                    continue;
                }
                if !other.resolve(ix, n2, &mut stack, &mut scratch) {
                    return;
                }
                let out = &*scratch.out;
                match subset(other.get(out), candidate.get(out), &mut work, out) {
                    None => return,
                    Some(false) => {}
                    Some(true) => remove[i / 64] |= 1 << (i % 64),
                }
            }
            let mut kept = 0;
            for i in 0..d.live.len() {
                let removed = remove[i / 64] & (1 << (i % 64)) != 0;
                if !scan_step(&mut work, scratch.out)
                    || (removed && !d.dominated.insert_admitted(d.live[i], scratch.out))
                {
                    // Close any gap before leaving the unsorted candidate for a retry.
                    let len = kept + d.live.len() - i;
                    d.live.copy_within(i.., kept);
                    d.signatures.copy_within(i.., kept);
                    d.live.truncate(len);
                    d.signatures.truncate(len);
                    return;
                }
                if !removed {
                    d.live[kept] = d.live[i];
                    d.signatures[kept] = d.signatures[i];
                    kept += 1;
                }
            }
            d.live.truncate(kept);
            d.signatures.truncate(kept);
        }
        if !preadmit_vec_push(&mut d.live, (r, n), scratch.out) {
            return;
        }
        if !preadmit_vec_push(&mut d.signatures, sig, scratch.out) {
            d.live.pop();
            return;
        }
        d.sorted += 1;
    }
}

/// Temporary capacities stay charged through the last read, including early
/// returns and unwinding. Declare the guard before the buffers it covers.
struct Scratch<'a, S: Sink> {
    out: &'a mut S,
    bytes: usize,
}

impl<'a, S: Sink> Scratch<'a, S> {
    fn new(out: &'a mut S) -> Self {
        Self { out, bytes: 0 }
    }

    fn admit(&mut self, bytes: usize) -> bool {
        let Some(total) = self.bytes.checked_add(bytes) else {
            self.out.speculative_overflow();
            return false;
        };
        if !self.out.admit_data(bytes) {
            return false;
        }
        self.bytes = total;
        true
    }

    fn try_vec<T>(&mut self, capacity: usize) -> Result<Vec<T>, ()> {
        let bytes = capacity
            .checked_mul(size_of::<T>())
            .ok_or_else(|| self.out.speculative_overflow())?;
        if !self.admit(bytes) {
            return Err(());
        }
        let mut v = Vec::new();
        v.try_reserve_exact(capacity)
            .map_err(|_| self.out.speculative_overflow())?;
        Ok(v)
    }

    fn insert_fillers(
        &mut self,
        map: &mut FxHashMap<Role, Vec<Ex>>,
        role: Role,
        fs: Vec<Ex>,
    ) -> bool {
        use super::dl_clause::{hash_table_bytes, next_hash_table_bytes};
        if map.len() == map.capacity() {
            let entry = size_of::<(Role, Vec<Ex>)>();
            let old = hash_table_bytes(map.capacity(), entry);
            let Some(next) = next_hash_table_bytes(map.capacity(), entry) else {
                self.out.speculative_overflow();
                return false;
            };
            if !self.admit(next) {
                return false;
            }
            map.reserve(1);
            self.bytes -= old;
            self.out.release_data(old);
        }
        map.insert(role, fs);
        true
    }

    fn push<T>(&mut self, v: &mut Vec<T>, item: T) -> bool {
        let old = v.capacity();
        if !preadmit_vec_push(v, item, self.out) {
            return false;
        }
        self.bytes += (v.capacity() - old) * size_of::<T>();
        true
    }

    fn release_vec<T>(&mut self, v: Vec<T>) {
        let bytes = v.capacity() * size_of::<T>();
        drop(v);
        if bytes != 0 {
            self.bytes -= bytes;
            self.out.release_data(bytes);
        }
    }
}

impl<S: Sink> Drop for Scratch<'_, S> {
    fn drop(&mut self) {
        if self.bytes != 0 {
            self.out.release_data(self.bytes);
        }
    }
}

/// Keep only a key's identity across admission callbacks. Dynamic payloads
/// are immutable, singleton keys live inline and only conjunctions need scratch.
#[derive(Default)]
struct Core {
    id: Ex,
    single: bool,
    flat: Vec<Ex>,
}

impl Core {
    fn resolve<S: Sink>(
        &mut self,
        ix: &Index,
        e: Ex,
        stack: &mut Vec<Ex>,
        scratch: &mut Scratch<'_, S>,
    ) -> bool {
        self.id = e;
        self.single = false;
        self.flat.clear();
        if scratch.out.borrowed_core(e).is_some() {
            return true;
        }
        match ix.head(e).node {
            Node::Top => return true,
            Node::Conj(..) => {}
            _ => {
                self.single = true;
                return true;
            }
        }
        if !scratch.push(stack, e) {
            return false;
        }
        let mut work = 0;
        while let Some(x) = stack.pop() {
            if !scan_step(&mut work, scratch.out) {
                return false;
            }
            match ix.head(x).node {
                Node::Conj(a, b) => {
                    if !scratch.push(stack, a) || !scratch.push(stack, b) {
                        return false;
                    }
                }
                Node::Top => {}
                _ if !scratch.push(&mut self.flat, x) => return false,
                _ => {}
            }
        }
        sort_core(&mut self.flat, &mut work, scratch.out)
    }

    fn get<'a>(&'a self, out: &'a impl Sink) -> &'a [Ex] {
        if self.single {
            std::slice::from_ref(&self.id)
        } else {
            out.borrowed_core(self.id).unwrap_or(&self.flat)
        }
    }
}

/// A signature of a sorted core, one bit for each of its expressions, so that the core of
/// a subset has a signature that is part of the other's.
#[inline]
fn signature(core: &[Ex]) -> u64 {
    core.iter()
        .fold(0, |s, &x| s | 1u64 << (x.wrapping_mul(0x9E37_79B1) >> 26))
}

/// The successors that no other dominates past which [`sync`] compares a successor with
/// none of them.
const LIVE_MOST: usize = 512;

/// Whether a dominated successor, which [`sync`] sorted, is the one by `r` in `n`.
fn is_dominated(ix: &Index, st: &State, r: Role, n: Ex) -> bool {
    dominates(ix)
        && st
            .extra
            .as_ref()
            .and_then(|x| x.horn.dom.as_deref())
            .is_some_and(|d| d.dominated.contains(&(r, n)))
}

/// The successors that `≤1 S.B` counts.
fn members(ix: &Index, st: &State, s: Role, b: Ex) -> Vec<Member> {
    let roles = &ix.roles;
    let mut k: Vec<Member> = Vec::new();
    if let Some(x) = &st.extra {
        let h = &x.horn;
        // the successors that a stopped sort left unsorted count as well
        let (sorted, rest) = if dominates(ix) {
            match h.dom.as_deref() {
                Some(d) => (&d.live[..], &h.succ.list[d.sorted..]),
                None => (&[][..], &h.succ.list[..]),
            }
        } else {
            (&h.succ.list[..], &h.succ.list[..0])
        };
        for &(r, n) in sorted.iter().chain(rest) {
            if roles.sub(r, s) && held_succ(st, n, b) {
                k.push(Member::Link(r, n));
            }
        }
    }
    if held_own(st, b) {
        for &l in &st.loops {
            if roles.sub(l, s) {
                k.push(Member::Loop(l));
            }
        }
    }
    k
}

/// The predecessors that `≤1 S.B` counts: the sources of backward links by roles under
/// S⁻ that hold B, with the role.
fn preds(ix: &Index, st: &State, s: Role, b: Ex) -> Vec<(Ex, Role)> {
    let roles = &ix.roles;
    let mut out = Vec::new();
    for (r, srcs) in &st.back {
        if roles.inv(*r).is_some_and(|i| roles.sub(i, s)) {
            for &m in &srcs.list {
                if held_pred(st, m, b) {
                    out.push((m, *r));
                }
            }
        }
    }
    out
}

/// The bytes a pair of [`Told`] takes in its list and its hash set.
const TOLD_BYTES: usize = 24;

/// The pairs of a predecessor and a successor whose core R6 sent the predecessor, which
/// a run that passes over dominated successors keeps so that it sends each core once,
/// with the bytes of the pairs it recorded since it was taken.
struct Told(Option<Small<(Ex, Ex)>>, usize);

impl Told {
    fn take(ix: &Index, st: &mut State) -> Told {
        Told(
            dominates(ix).then(|| {
                hs(st)
                    .dom
                    .as_deref_mut()
                    .map_or_else(Small::default, |d| std::mem::take(&mut d.told))
            }),
            0,
        )
    }
    /// Puts the record back and charges the pairs it recorded to the run's memory, once
    /// for all of them; a run past its budget stops at its next check.
    fn put<S: Sink>(self, st: &mut State, out: &mut S) {
        if let Some(t) = self.0
            && (!t.list.is_empty() || hs(st).dom.is_some())
        {
            if hs(st).dom.is_none() && !out.admit_data(std::mem::size_of::<DomSt>()) {
                return;
            }
            hs(st).dom.get_or_insert_with(Box::default).told = t;
        }
        if self.1 > 0 {
            out.keep_data(self.1);
        }
    }
    /// Whether R6 has still to send `m` the core of `n`, which it records.
    fn first(&mut self, m: Ex, n: Ex) -> bool {
        let Some(t) = self.0.as_mut() else {
            return true;
        };
        if !t.insert((m, n)) {
            return false;
        }
        self.1 += TOLD_BYTES;
        true
    }
}

/// Sends a context the conjunction that `n` stands for.
fn send_core<S: Sink>(ix: &Index, to: Ex, n: Ex, out: &mut S) {
    let mut core = Vec::new();
    out.core(ix, n, &mut core);
    for m in core {
        out.send(to, Concl::Sub(m));
    }
}

/// A successor by `r` in `n`, which the context links to unless `sent` says the EL rule
/// of an existential restriction did. The answer says whether the successor was new.
#[inline(always)]
pub fn succ<S: Sink>(
    ix: &Index,
    me: Ex,
    st: &mut State,
    r: Role,
    n: Ex,
    sent: bool,
    out: &mut S,
) -> bool {
    out.horn_succ(ix, me, st, r, n, sent)
}

// SAFETY: `.text.sparkles_sat` is a valid Linux ELF executable `.text.*` input section;
// only the hot `Out` specialization enters it so cold `Sink` edits stay in ordinary `.text`.
#[cfg_attr(target_os = "linux", unsafe(link_section = ".text.sparkles_sat"))]
pub(super) fn succ_sat(
    ix: &Index,
    me: Ex,
    st: &mut State,
    r: Role,
    n: Ex,
    sent: bool,
    out: &mut Out<'_, '_>,
) -> bool {
    succ_body(ix, me, st, r, n, sent, out)
}

pub(super) fn succ_cold<S: Sink>(
    ix: &Index,
    me: Ex,
    st: &mut State,
    r: Role,
    n: Ex,
    sent: bool,
    out: &mut S,
) -> bool {
    succ_body(ix, me, st, r, n, sent, out)
}

#[inline(always)]
fn succ_body<S: Sink>(
    ix: &Index,
    me: Ex,
    st: &mut State,
    r: Role,
    n: Ex,
    sent: bool,
    out: &mut S,
) -> bool {
    let roles = &ix.roles;
    // a link that the Horn rules give the context beside one to the same context by a
    // subrole says nothing new: every rule reads a link's role as a role under another,
    // through a chain that the subrole composes as well, or against a clash that the
    // subrole has too (roadmap item 1025)
    // only in a run with individuals, whose asserted inverse pairs make such links,
    // so that a run without them searches for none
    if !sent
        && ix.has_individuals()
        && st
            .extra
            .as_ref()
            .is_some_and(|x| x.horn.succ.list.len() <= COVERED_MOST && covered(ix, &x.horn, r, n))
    {
        return false;
    }
    if !hs(st).succ.insert((r, n)) {
        return false;
    }
    debug_assert!(
        ix.horn.as_ref().is_none_or(|h| !h.dead_over(roles, r)),
        "a link by a role under one whose universals the automata dropped"
    );
    if !sent {
        out.send(n, Concl::Back(me, r));
        if roles.keeps_forward(r) {
            out.me(Concl::Fwd(r, n));
        }
        if roles.is_empty_role(r) {
            out.me(Concl::Sub(BOTTOM));
        }
    }
    // a real context's successors are real (roadmap item 692); the EL rule sent `Real`
    // to a successor it created
    if st.real && !sent {
        out.send(n, Concl::Real(me));
        if real_back_along(ix, r) {
            out.send(n, Concl::RealBack(me));
        }
    }
    let h = hs(st);
    for &b in &h.fills {
        out.send(n, Concl::PredIn(me, b));
    }
    // R5 reads the successors that no other dominates as they come, so a context with an
    // at-most restriction sorts them here; R3 reads them at the end of the activation,
    // whose flush sorts them and passes over the dominated ones it finds pending
    if has_atmost(ix, st) {
        sync(ix, st, out);
        if is_dominated(ix, st, r, n) {
            return true;
        }
    }
    let real = st.real;
    let bottom = st.bottom;
    let back = &st.back;
    let h = &mut st.extra.as_mut().expect("the context's Horn state").horn;
    if !h.dirty && h.all_roles.iter().any(|&s| roles.sub(r, s)) {
        let mut skip = real && !bottom && matches!(ix.head(n).node, Node::Nominal(_));
        if skip {
            let mut work = 0usize;
            for &(s, a) in &h.alls {
                work += 1;
                if work.is_multiple_of(POLL) && !out.go_on() {
                    return false;
                }
                if roles.sub(r, s) && a != TOP && a != n {
                    match r4_covers_poll(ix, back, s, a, n, &mut work, out) {
                        Some(true) => {}
                        Some(false) => {
                            skip = false;
                            break;
                        }
                        None => return false,
                    }
                }
            }
            if skip
                && !h.holders.is_empty()
                && let Some(hi) = ix.horn.as_deref()
            {
                let r_sup = roles.sup.get(r as usize).map_or(&[][..], Vec::as_slice);
                'holders: for &hd in &h.holders {
                    for &(s, a) in hi.blocks.r3_of(hd) {
                        work += 1;
                        if work.is_multiple_of(POLL) && !out.go_on() {
                            return false;
                        }
                        if role_sub_sup(r, r_sup, s) && a != TOP && a != n {
                            match r4_covers_poll(ix, back, s, a, n, &mut work, out) {
                                Some(true) => {}
                                Some(false) => {
                                    skip = false;
                                    break 'holders;
                                }
                                None => return false,
                            }
                        }
                    }
                }
            }
        }
        if !skip && !queue_pair(&mut h.pending, (r, n), out) {
            return false;
        }
    }
    let mut i = 0;
    while let Some((s, b)) = atmost_at(ix, st, i) {
        if roles.sub(r, s) && held_succ(st, n, b) {
            counted(ix, me, st, s, b, Member::Link(r, n), out);
        }
        i += 1;
    }
    true
}

/// R3: the successor by `r` in `n` with the fillers of the universals on the superroles
/// of `r`. With `DEFER`, the conjunction leaves out the states of the automata that the
/// successor does not need ([`deferred`]).
fn extend<S: Sink, const DEFER: bool>(
    ix: &Index,
    real: bool,
    fs: &[Ex],
    (r, n): (Role, Ex),
    work: &mut usize,
    sends: &mut Sends,
    out: &mut S,
) -> bool {
    if fs.is_empty() {
        return false;
    }
    let mut scratch = Scratch::new(out);
    let kept;
    let mut gave = false;
    let fs = if DEFER {
        match deferred(ix, fs, n, r, sends, &mut scratch, &mut gave) {
            Err(()) => {
                sends.stop = true;
                return false;
            }
            Ok(Some(k)) => {
                kept = k;
                &kept[..]
            }
            Ok(None) => fs,
        }
    } else {
        fs
    };
    if DEFER && fs.is_empty() {
        return gave;
    }
    let mut target = Core::default();
    let mut stack = Vec::new();
    if !target.resolve(ix, n, &mut stack, &mut scratch) {
        return false;
    }
    let Some(len) = target.get(scratch.out).len().checked_add(fs.len()) else {
        scratch.out.speculative_overflow();
        return false;
    };
    let proofs = scratch.out.proven(n).is_some();
    let prune = proofs && !DEFER && ix.horn.as_ref().is_some_and(|h| h.has_fresh_subsumptions());
    // Keep the merged core and its overlay of new fillers together.
    // Most extensions need only the stack, including the ones that
    // turn out to add nothing. Charge the entire spill before writing.
    let Some(space) = len.checked_add(if prune { fs.len() } else { 0 }) else {
        scratch.out.speculative_overflow();
        return false;
    };
    let mut local = [0; 64];
    let mut spill;
    let buf = if space <= local.len() {
        &mut local[..space]
    } else {
        if !scratch.admit(space.saturating_mul(size_of::<Ex>())) {
            return false;
        }
        spill = vec![0; space];
        spill.as_mut_slice()
    };
    let (core, added) = buf.split_at_mut(len);
    let (mut used, mut extra) = (0, 0);
    let out = &mut *scratch.out;
    let before = target.get(out);
    // The core is canonical, and the per-role fillers are sorted and
    // deduplicated once per flush. Deferral only removes entries. Merge
    // the two runs instead of sorting their union for each successor.
    let mut rest = before;
    'new: for &v in fs {
        if proof_step(work, out).is_err() {
            return false;
        }
        while let Some((&e, tail)) = rest.split_first()
            && e < v
        {
            if proof_step(work, out).is_err() {
                return false;
            }
            core[used] = e;
            used += 1;
            rest = tail;
        }
        if v == TOP || rest.first() == Some(&v) {
            continue;
        }
        if proofs && !matches!(ix.head(v).node, Node::Nominal(_)) {
            if proves(out, n, v) || (prune && proves(out, TOP, v)) {
                continue;
            }
            for &b in before {
                if proof_step(work, out).is_err() {
                    return false;
                }
                if proves(out, b, v) {
                    continue 'new;
                }
            }
        }
        if prune {
            added[extra] = v;
            extra += 1;
        }
        core[used] = v;
        used += 1;
    }
    for &e in rest {
        if proof_step(work, out).is_err() {
            return false;
        }
        core[used] = e;
        used += 1;
    }
    if used == before.len() {
        return DEFER && gave;
    }
    // Only new fillers can displace existing core members. Keep the
    // additions themselves, even when two of them imply each other.
    if prune {
        let added = &added[..extra];
        let mut kept = 0;
        let mut next = 0;
        'member: for i in 0..used {
            if proof_step(work, out).is_err() {
                return false;
            }
            let e = core[i];
            if added.get(next) == Some(&e) {
                next += 1;
            } else if !matches!(ix.head(e).node, Node::Nominal(_)) {
                for &a in added {
                    if proof_step(work, out).is_err() {
                        return false;
                    }
                    if proves(out, a, e) {
                        continue 'member;
                    }
                }
            }
            core[kept] = e;
            kept += 1;
        }
        used = kept;
    }
    let core = &core[..used];
    let m = match named(ix, real, core) {
        Some(a) => {
            send_named(a, core, sends, out);
            if sends.stop {
                return false;
            }
            if a != n {
                out.me(Concl::Succ(r, a));
            }
            // the individual can be the context itself, whose conclusions wait in the
            // activation's own list, so the caller applies them before it ends
            return true;
        }
        None if core.len() == 1 => core[0],
        None => match out.conjunction(core) {
            Some(m) => m,
            None => return false,
        },
    };
    out.me(Concl::Succ(r, m));
    true
}

/// Scratch for one activation of the deferred Horn rules.
#[derive(Default)]
struct ActivationProfile {
    /// Tokens of the watched expressions derived by this activation.
    local: Vec<u64>,
    /// New links whose target profiles [`publish`] reads.
    new_succ: Vec<Ex>,
    /// Successors that published a profile. [`flush_defer`] extends their links again.
    succ: Vec<Ex>,
    /// New backward links whose source profiles [`publish`] reads.
    new_pred: Vec<Ex>,
    /// Predecessors that published a profile.
    pred: Vec<Ex>,
    /// Entries of `succ` that a flush of this activation has read.
    done: usize,
}

thread_local! {
    // Keep the five vector headers out of the native addon's bounded TLS segment.
    // Only threads running deferred rules allocate the scratch, once per thread.
    static PROFILE: std::cell::RefCell<Box<ActivationProfile>> = std::cell::RefCell::default();
    /// Whether the flush on this thread left a state out of a successor's conjunction.
    static DEFER_SKIPPED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// The tables of a run that defers the states of the automata.
#[inline]
fn defer(ix: &Index) -> Option<&Defer> {
    ix.horn.as_ref().and_then(|h| h.defer.as_deref())
}

/// Starts an activation of a run that defers the states of the automata: what the last
/// activation on this thread left unread is another context's.
pub fn profile_begin() {
    PROFILE.with_borrow_mut(|p| {
        p.local.clear();
        p.new_succ.clear();
        p.succ.clear();
        p.new_pred.clear();
        p.pred.clear();
        p.done = 0;
    });
}

/// The context derived `d`: the tokens of the states that wait for it join the profile.
pub fn profile_sub(ix: &Index, d: Ex) {
    let Some(df) = defer(ix) else { return };
    let watch = df.watch(d);
    if !watch.is_empty() {
        PROFILE.with_borrow_mut(|p| p.local.extend_from_slice(watch));
    }
}

/// The context links to `n` by `r`, so the profile of `n` joins its own, and R3 extends
/// the new link at the end of the activation as it extends every new link. A link along
/// which a state can go to `n` and come back as a different state marks this context with
/// `zig_token(k)` (not `token(k, TOP)`).
pub fn profile_succ(ix: &Index, r: Role, n: Ex) {
    PROFILE.with_borrow_mut(|p| p.new_succ.push(n));
    let Some(d) = defer(ix) else { return };
    let turns = d.turns(r);
    let ex = d.succ_exist(r);
    if !turns.is_empty() || !ex.is_empty() {
        PROFILE.with_borrow_mut(|p| {
            p.local.extend(turns.iter().map(|&k| zig_token(k)));
            p.local.extend_from_slice(ex);
        });
    }
}

/// The context has a loop by `r`: a loop that turns a state of key `k` into a different
/// state marks this context with `zig_token(k)`, and a loop that can trigger an
/// `exist_of` rule emits its `exist_token`.
pub fn profile_loop(ix: &Index, r: Role) {
    let Some(d) = defer(ix) else { return };
    let turns = d.loop_turns(r);
    let ex = d.loop_exist(r);
    if !turns.is_empty() || !ex.is_empty() {
        PROFILE.with_borrow_mut(|p| {
            p.local.extend(turns.iter().map(|&k| zig_token(k)));
            p.local.extend_from_slice(ex);
        });
    }
}

/// The successor `n` published a profile, which this context reads at the end of its
/// activation. The message stores nothing.
pub fn profile_changed(n: Ex) -> bool {
    PROFILE.with_borrow_mut(|p| p.succ.push(n));
    false
}

/// The predecessor `m` published a profile, which this context reads at the end of its
/// activation. The message stores nothing.
pub fn pred_profile_changed(m: Ex) -> bool {
    PROFILE.with_borrow_mut(|p| p.pred.push(m));
    false
}

/// A backward link from `e` by `r`: the source reads this context's profile when it has
/// published one, and this context reads the source's profile when tokens flow forward
/// along `r`.
pub fn profile_back<S: Sink>(ix: &Index, me: Ex, e: Ex, r: Role, out: &mut S) {
    let Some(d) = defer(ix) else { return };
    let bex = d.back_exist(r);
    if !bex.is_empty() {
        PROFILE.with_borrow_mut(|p| p.local.extend_from_slice(bex));
    }
    if e != me && d.reads_succ(r) && !out.profile(me).is_empty() {
        out.send(e, Concl::SuccIn(me, TOP));
    }
    if e != me && d.reads_pred(r) {
        PROFILE.with_borrow_mut(|p| p.new_pred.push(e));
    }
}

/// Marks the links to the successors whose profile the activation heard of, for R3 to
/// extend them again with the states they need now.
pub(super) fn record_profile_pending<S: Sink>(ix: &Index, st: &mut State, out: &mut S) {
    let Some(d) = defer(ix) else { return };
    let mut changed = PROFILE.with_borrow_mut(|p| {
        let done = p.done;
        p.done = p.succ.len();
        p.succ.get(done..).map_or(Vec::new(), <[Ex]>::to_vec)
    });
    if changed.is_empty() {
        return;
    }
    let Some(x) = st.extra.as_mut() else { return };
    let h = &mut x.horn;
    // a flush after a new universal extends every successor
    if h.dirty || h.all_roles.is_empty() {
        return;
    }
    changed.sort_unstable();
    changed.dedup();
    let roles = &ix.roles;
    let mut work = 0usize;
    for &(r, n) in &h.succ.list {
        work += 1;
        if work.is_multiple_of(POLL) && !out.go_on() {
            return;
        }
        if changed.binary_search(&n).is_err() || !d.carries(r) {
            continue;
        }
        for &s in &h.all_roles {
            work += 1;
            if work.is_multiple_of(POLL) && !out.go_on() {
                return;
            }
            if roles.sub(r, s) {
                if !queue_pair(&mut h.pending, (r, n), out) {
                    return;
                }
                break;
            }
        }
    }
}

/// Whether the context can stand for the same element as another context, which then
/// reads what this one holds: it is an individual's, derives an individual, or R7 gave it
/// a partner or made it singular. Such a context needs every state.
fn shares_element(ix: &Index, me: Ex, st: &State) -> bool {
    matches!(ix.head(me).node, Node::Nominal(_))
        || st.extra.as_ref().is_some_and(|x| {
            !x.noms.is_empty()
                || !x.members.list.is_empty()
                || !x.horn.same.list.is_empty()
                || x.horn.singular
                || x.horn.counted
        })
}

/// Publishes the context's profile at the end of its activation, in a run that defers
/// the states of the automata: the tokens of the watched expressions it holds, the
/// tokens pulled from successors along `r` (need tokens backward along R3, reachability
/// tokens backward along R4), and the tokens pulled from predecessors along `r` (need
/// tokens forward along R4, reachability tokens forward along R3). A new reachability
/// token also adds the need tokens of its conflicting deferred partners. A profile only
/// grows. The neighbours that read it are told when it changed. A link from the context
/// to itself makes it its own predecessor. It records the new profile in
/// [`ActivationProfile::succ`] and extends the link again. The call then returns true
/// and the activation goes on to flush.
#[inline(never)]
pub fn publish<S: Sink>(ix: &Index, me: Ex, st: &State, out: &mut S) -> bool {
    let Some(d) = defer(ix) else { return false };
    // Release the borrow before a self-link can queue another profile change.
    let (mut add, mut changed, mut pred_changed) = PROFILE.with_borrow_mut(|p| {
        let mut changed = std::mem::take(&mut p.succ);
        changed.append(&mut p.new_succ);
        let mut pred_changed = std::mem::take(&mut p.pred);
        pred_changed.append(&mut p.new_pred);
        p.done = 0;
        (std::mem::take(&mut p.local), changed, pred_changed)
    });
    let roles = &ix.roles;
    if !changed.is_empty()
        && let Some(x) = &st.extra
    {
        changed.sort_unstable();
        changed.dedup();
        let mut work = 0usize;
        for &(r, n) in &x.horn.succ.list {
            if !d.reads_succ(r) || changed.binary_search(&n).is_err() {
                continue;
            }
            let theirs = out.profile(n);
            work += 1 + theirs.len();
            if work >= POLL {
                work = 0;
                if !out.go_on() {
                    return false;
                }
            }
            let inv = roles.inv(r);
            add.extend(theirs.iter().copied().filter(|&t| {
                if is_down(t) {
                    return false;
                }
                let k = token_key(t);
                if is_zig(t) {
                    d.passes(k, r) && inv.is_some_and(|i| d.passes(k, i))
                } else {
                    d.passes(k, r)
                }
            }));
        }
    }
    let mine = out.profile(me);
    // collect any zig keys this context holds (existing or newly arrived)
    let mut new_zig_keys: Vec<u32> = Vec::new();
    for &t in &add {
        if is_zig(t) && mine.binary_search(&t).is_err() {
            new_zig_keys.push(token_key(t));
        }
    }
    new_zig_keys.sort_unstable();
    new_zig_keys.dedup();
    let mine_has_any_zig = mine.iter().any(|&t| is_zig(t));
    if !st.back.is_empty()
        && (!new_zig_keys.is_empty() || (mine_has_any_zig && !pred_changed.is_empty()))
    {
        pred_changed.sort_unstable();
        pred_changed.dedup();
        let mut work = 0usize;
        for (r, srcs) in &st.back {
            if !d.reads_pred(*r) {
                continue;
            }
            let Some(inv) = roles.inv(*r) else {
                continue;
            };
            for &e in &srcs.list {
                let pred_is_new = pred_changed.binary_search(&e).is_ok();
                if !pred_is_new && new_zig_keys.is_empty() {
                    continue;
                }
                let theirs = out.profile(e);
                work += 1 + theirs.len();
                if work >= POLL {
                    work = 0;
                    if !out.go_on() {
                        return false;
                    }
                }
                for &t in theirs {
                    if is_zig(t) {
                        continue;
                    }
                    let k = token_key(t);
                    if !d.passes(k, inv) {
                        continue;
                    }
                    let want = if pred_is_new {
                        mine.binary_search(&zig_token(k)).is_ok()
                            || new_zig_keys.binary_search(&k).is_ok()
                    } else {
                        new_zig_keys.binary_search(&k).is_ok()
                    };
                    if want {
                        add.push(DOWN_BIT | t);
                    }
                }
            }
        }
    }
    if shares_element(ix, me, st) {
        add.extend((0..d.keys()).map(|k| token(k, TOP)));
    }
    if add.is_empty() {
        return false;
    }
    add.sort_unstable();
    add.dedup();
    add.retain(|t| mine.binary_search(t).is_err());
    if add.is_empty() {
        return false;
    }
    let gained_up_or_zig = add.iter().any(|&t| !is_down(t));
    let mut gained_zig_need_keys: Vec<u32> = Vec::new();
    for &t in &add {
        if !is_zig(t) {
            let k = token_key(t);
            if d.key_has_zig(k) {
                gained_zig_need_keys.push(k);
            }
        }
    }
    gained_zig_need_keys.sort_unstable();
    gained_zig_need_keys.dedup();
    let mut all = Vec::with_capacity(mine.len() + add.len());
    all.extend_from_slice(mine);
    all.extend_from_slice(&add);
    all.sort_unstable();
    if out.publish_profile(me, &all) != Some(true) {
        return false;
    }
    let mut self_link = false;
    if gained_up_or_zig {
        for (r, srcs) in &st.back {
            if d.reads_succ(*r) {
                for &e in &srcs.list {
                    if e != me {
                        out.send(e, Concl::SuccIn(me, TOP));
                    } else {
                        self_link = true;
                    }
                }
            }
        }
    }
    let mut re_flush = false;
    if !gained_zig_need_keys.is_empty()
        && let Some(x) = &st.extra
    {
        for &(r, n) in &x.horn.succ.list {
            if n != me && d.reads_pred(r) {
                out.send(n, Concl::PredIn(me, TOP));
            }
            if d.carries(r) {
                let nprof = out.profile(n);
                if gained_zig_need_keys
                    .iter()
                    .any(|&k| nprof.binary_search(&zig_token(k)).is_ok())
                {
                    profile_changed(n);
                    re_flush = true;
                }
            }
        }
    }
    if self_link {
        profile_changed(me);
    }
    self_link || re_flush
}

/// The fillers of `fs` that R3 gives the successor by `r` in `n` in a run that defers
/// the states of the automata, or `None` when it gives them all. A state stays out when
/// the link can leave one out and neither the successor's UP-need profile nor (for a
/// zig-capable successor) this context's UP/DOWN-need profile needs it, and no other
/// state in `fs` belongs to a conflicting deferred unfolding. A universal `∀l.p` among
/// the told subsumers of a state that the successor would hold applies to the context
/// itself when the inverse of the link's role is under `l`, so the context takes `p`
/// here, which the successor would send it by R4 if it held the state. `gave` says
/// whether the context took one.
#[inline(never)]
fn deferred<S: Sink>(
    ix: &Index,
    fs: &[Ex],
    n: Ex,
    r: Role,
    sends: &mut Sends,
    parent: &mut Scratch<'_, S>,
    gave: &mut bool,
) -> Result<Option<Vec<Ex>>, ()> {
    let Some(d) = defer(ix) else { return Ok(None) };
    if !d.carries(r) {
        return Ok(None);
    }
    let mut work = 0;
    let mut has_state = false;
    for &a in fs {
        if !scan_step(&mut work, parent.out) {
            return Err(());
        }
        if d.state(a).is_some() {
            has_state = true;
            break;
        }
    }
    if !has_state {
        return Ok(None);
    }
    let roles = &ix.roles;
    let inv = roles.inv(r);
    let link_ex = d.link_exist(r);
    let mut scratch = Scratch::new(parent.out);
    if !scratch.admit(fs.len() * size_of::<bool>()) {
        return Err(());
    }
    let mut kept_flag = vec![false; fs.len()];
    let mut kept_count = 0usize;
    // Read one pair of profiles for the entire decision, then release the
    // borrows before growing the lists of back edges and tags.
    let prof = scratch.out.profile(n);
    let my_prof = scratch.out.profile(sends.me);
    for (idx, &a) in fs.iter().enumerate() {
        if !scan_step(&mut work, scratch.out) {
            return Err(());
        }
        let keep = d.state(a).is_none_or(|s| {
            d.needed(s, prof)
                || (!link_ex.is_empty() && d.needed(s, link_ex))
                || (prof.binary_search(&zig_token(s.key)).is_ok() && d.needed_any(s, my_prof))
        });
        kept_flag[idx] = keep;
        kept_count += usize::from(keep);
    }
    let mut back: Vec<Ex> = Vec::new();
    let mut tagged: Vec<(u32, u32, usize)> = Vec::new();
    let mut skipped_tagged = false;
    for (idx, &a) in fs.iter().enumerate() {
        if !scan_step(&mut work, scratch.out) {
            return Err(());
        }
        let Some(s) = d.state(a) else { continue };
        if let Some(i) = inv
            && d.passes(s.key, i)
        {
            for &t in ix.told_of(ix.head(a)) {
                if !scan_step(&mut work, scratch.out) {
                    return Err(());
                }
                if let Node::Forall(l, p) = ix.head(t).node
                    && roles.sub(i, l)
                    && !scratch.push(&mut back, p)
                {
                    return Err(());
                }
            }
            if let Some(hi) = ix.horn.as_deref() {
                for &(l, p) in hi.blocks.all_of(a) {
                    if !scan_step(&mut work, scratch.out) {
                        return Err(());
                    }
                    if roles.sub(i, l) && !scratch.push(&mut back, p) {
                        return Err(());
                    }
                }
            }
        }
        let tags = d.state_tags(s);
        skipped_tagged |= !kept_flag[idx] && !tags.is_empty();
        collect_tags(tags, s.group, idx, &mut tagged, &mut work, &mut scratch)?;
    }
    if skipped_tagged && tagged.len() >= 2 {
        super::dl_rules::sort_polled(&mut tagged, &mut |_| {
            scan_step(&mut work, scratch.out).then_some(()).ok_or(())
        })?;
        kept_count += keep_conflicts(&tagged, &mut kept_flag, &mut work, scratch.out)?;
    }
    for a in back {
        if !scan_step(&mut work, scratch.out) || !sends.me(Concl::Sub(a), scratch.out) {
            return Err(());
        }
        *gave = true;
    }
    if kept_count == fs.len() {
        return Ok(None);
    }
    // The filtered vector lives through the caller's combined-core allocation.
    let bytes = kept_count * size_of::<Ex>();
    if bytes != 0 && !scratch.admit(bytes) {
        return Err(());
    }
    scratch.bytes -= bytes;
    parent.bytes += bytes;
    let mut kept = Vec::with_capacity(kept_count);
    for (idx, &a) in fs.iter().enumerate() {
        if !scan_step(&mut work, scratch.out) {
            return Err(());
        }
        if kept_flag[idx] {
            kept.push(a);
        }
    }
    DEFER_SKIPPED.with(|c| c.set(true));
    Ok(Some(kept))
}

/// A single deferred state may have many conflict tags.
fn collect_tags<S: Sink>(
    tags: &[u32],
    group: u32,
    idx: usize,
    tagged: &mut Vec<(u32, u32, usize)>,
    work: &mut usize,
    scratch: &mut Scratch<'_, S>,
) -> Result<(), ()> {
    for &tag in tags {
        if !scan_step(work, scratch.out) || !scratch.push(tagged, (tag, group, idx)) {
            return Err(());
        }
    }
    Ok(())
}

/// Tags are sorted by tag and then by group. A run spans distinct unfoldings
/// exactly when its first and last groups differ.
fn keep_conflicts(
    tagged: &[(u32, u32, usize)],
    kept_flag: &mut [bool],
    work: &mut usize,
    out: &impl Sink,
) -> Result<usize, ()> {
    let mut kept_count = 0;
    let mut start = 0;
    for (i, &(tag, group, _)) in tagged.iter().enumerate() {
        if !scan_step(work, out) {
            return Err(());
        }
        if tagged.get(i + 1).is_some_and(|next| next.0 == tag) {
            continue;
        }
        if tagged[start].1 != group {
            for &(_, _, idx) in &tagged[start..=i] {
                if !scan_step(work, out) {
                    return Err(());
                }
                if !kept_flag[idx] {
                    kept_flag[idx] = true;
                    kept_count += 1;
                }
            }
        }
        start = i + 1;
    }
    Ok(kept_count)
}

/// The neighbours of the context along which a run that defers the states of the automata
/// can have left a state out of this context, forwarded one from an earlier lazy context,
/// or returned one by R4. A world that takes a copy of the context wakes those reachable
/// along these edges that are lazy and real, since it activates no other context of the
/// global state and a state that such a context left out would otherwise never reach this
/// context there.
pub fn deferring_sources(ix: &Index, me: Ex, st: &State) -> Vec<Ex> {
    let Some(d) = defer(ix) else {
        return Vec::new();
    };
    let mut srcs: Vec<Ex> = st
        .back
        .iter()
        .filter(|(r, _)| d.reads_succ(*r))
        .flat_map(|(_, s)| s.list.iter().copied())
        .filter(|&e| e != me)
        .collect();
    if let Some(x) = &st.extra {
        srcs.extend(
            x.horn
                .succ
                .list
                .iter()
                .filter(|&&(r, n)| n != me && d.reads_pred(r))
                .map(|&(_, n)| n),
        );
    }
    srcs.sort_unstable();
    srcs.dedup();
    srcs
}

/// Whether a flush of a run that deferred the states of the automata left a state out of
/// one of the context's successors.
pub fn is_lazy(st: &State) -> bool {
    st.extra.as_ref().is_some_and(|x| x.horn.lazy)
}

/// Makes the next flush of a context extend every successor again with every filler,
/// when a flush of a run that deferred the states of the automata left one out. A world
/// calls it before its flush, since its rules defer no state and its contexts read no
/// profile.
pub fn undefer(st: &mut State) {
    if let Some(x) = st.extra.as_mut()
        && x.horn.lazy
    {
        x.horn.lazy = false;
        x.horn.dirty = true;
        x.horn.flushed_alls = 0;
        x.horn.flushed_holders = 0;
        x.horn.flushed_succ = 0;
    }
}

/// The individual that stands for the conjunction `core` as a successor of a real
/// context, when the core holds one (roadmap item 869). The context has an instance,
/// whose successor in the conjunction is the individual, so the individual holds the
/// rest of the core, which [`send_named`] sends it, and the context links to the
/// individual's own context where it would link to the conjunction's. The conjunction's
/// context would be real and derive the individual, and the two would exchange
/// everything they hold, so the link reads the same conclusions from either.
fn named(ix: &Index, real: bool, core: &[Ex]) -> Option<Ex> {
    if !real {
        return None;
    }
    core.iter()
        .copied()
        .find(|&e| matches!(ix.head(e).node, Node::Nominal(_)))
}

/// What a flush keeps of the conclusions it gives its own context and of its sends to
/// individuals.
struct Sends {
    /// the context of the flush
    me: Ex,
    /// the conclusions that R5 and the step to an individual gave the context itself
    own: FxHashSet<Concl>,
    /// Core entries visited across all named sends in this flush.
    work: usize,
    /// whether an admission or a check of the run's bounds stopped the run
    stop: bool,
}

/// The deduplication table spans both R5 and R3. Keep it charged until the
/// flush returns, including on cancellation or refused growth.
struct FlushSends<'a, S: Sink> {
    sends: Sends,
    out: &'a mut S,
}

impl<'a, S: Sink> FlushSends<'a, S> {
    fn new(me: Ex, out: &'a mut S) -> Self {
        Self {
            sends: Sends {
                me,
                own: FxHashSet::default(),
                work: 0,
                stop: false,
            },
            out,
        }
    }
}

impl<S: Sink> Drop for FlushSends<'_, S> {
    fn drop(&mut self) {
        let own = std::mem::take(&mut self.sends.own);
        if own.capacity() != 0 {
            let bytes = super::dl_clause::hash_table_bytes(own.capacity(), size_of::<Concl>());
            drop(own);
            self.out.release_data(bytes);
        }
    }
}

impl Sends {
    /// Gives the context itself a conclusion, once in a flush. The conclusions wait in
    /// the activation's own list, which no bound counts, and successors by several roles
    /// give the context the same ones. The list then takes each member of the cores and
    /// each filler that the context reads once, each loop once, and one link for each
    /// pair of a role and the target of R5. A flush merges the successors of one at-most
    /// restriction and leaves the others to the next, so the pairs are those of one
    /// restriction (roadmap item 1026).
    fn me<S: Sink>(&mut self, c: Concl, out: &mut S) -> bool {
        use super::dl_clause::{hash_table_bytes, next_hash_table_bytes};
        if self.own.len() == self.own.capacity() {
            if self.own.contains(&c) {
                return true;
            }
            let entry = size_of::<Concl>();
            let old = hash_table_bytes(self.own.capacity(), entry);
            let Some(next) = next_hash_table_bytes(self.own.capacity(), entry) else {
                out.speculative_overflow();
                self.stop = true;
                return false;
            };
            // The old table remains live while the new table is allocated.
            if !out.admit_data(next) {
                self.stop = true;
                return false;
            }
            if self.own.try_reserve(1).is_err() {
                out.release_data(next);
                out.speculative_overflow();
                self.stop = true;
                return false;
            }
            out.release_data(old);
        }
        if self.own.insert(c) {
            out.me(c);
        }
        true
    }
}

/// Sends the individual `a` the other members of the conjunction `core`. One flush can
/// send a conjunction for each successor before the activation applies a conclusion, so
/// the messages to another context are counted against the run's bounds, and
/// `sends.stop` says that the run stopped there. The context itself takes each member
/// once in a flush ([`Sends::me`]).
fn send_named<S: Sink>(a: Ex, core: &[Ex], sends: &mut Sends, out: &mut S) {
    let local = a == sends.me;
    for &e in core {
        if !scan_step(&mut sends.work, out) {
            sends.stop = true;
            return;
        }
        if e == a {
            continue;
        }
        if local {
            if !sends.me(Concl::Sub(e), out) {
                return;
            }
        } else {
            out.send(a, Concl::Sub(e));
        }
    }
    if !local {
        sends.stop |= !out.sent_go_on();
    }
}

/// R3 at the end of an activation, over the successors that came since the last call, or
/// over all of them when a universal came. Each successor is extended once with every
/// universal the context holds by then, so that universals that come one after another
/// create no context for each conjunction on the way. The answer is whether it sent a
/// conclusion to the context.
#[inline(always)]
pub fn flush<S: Sink>(ix: &Index, me: Ex, st: &mut State, out: &mut S) -> bool {
    out.horn_flush(ix, me, st)
}

// SAFETY: `.text.sparkles_sat` is a valid Linux ELF executable `.text.*` input section;
// only the hot `Out` specialization enters it so cold `Sink` edits stay in ordinary `.text`.
#[cfg_attr(target_os = "linux", unsafe(link_section = ".text.sparkles_sat"))]
pub(super) fn flush_sat(ix: &Index, me: Ex, st: &mut State, out: &mut Out<'_, '_>) -> bool {
    flush_body::<_, false>(ix, me, st, out)
}

pub(super) fn flush_cold<S: Sink>(ix: &Index, me: Ex, st: &mut State, out: &mut S) -> bool {
    flush_body::<_, false>(ix, me, st, out)
}

/// [`flush`] in a run that defers the states of the automata (F24, "Deferred states of
/// the Horn rules"). The successors whose profile changed in this activation are
/// extended again, since they may need a state that the last flush left out.
#[inline(never)]
pub fn flush_defer<S: Sink>(ix: &Index, me: Ex, st: &mut State, out: &mut S) -> bool {
    record_profile_pending(ix, st, out);
    if out.stopped() {
        return false;
    }
    DEFER_SKIPPED.with(|c| c.set(false));
    let sent = flush_body::<_, true>(ix, me, st, out);
    if DEFER_SKIPPED.with(|c| c.replace(false))
        && let Some(x) = st.extra.as_mut()
    {
        x.horn.lazy = true;
    }
    sent
}

#[inline(always)]
fn flush_body<S: Sink, const DEFER: bool>(ix: &Index, me: Ex, st: &mut State, out: &mut S) -> bool {
    let Some(x) = st.extra.as_mut() else {
        return false;
    };
    let h = &mut x.horn;
    if !h.dirty && h.pending.is_empty() && h.merges.is_empty() {
        return false;
    }
    sync(ix, st, out);
    let h = &mut st.extra.as_mut().expect("the context's Horn state").horn;
    if out.stopped() {
        return false;
    }
    let mut flush = FlushSends::new(me, out);
    let sends = &mut flush.sends;
    let mut merges = PairBatch::take(&mut h.merges, flush.out);
    merges.pairs.sort_unstable();
    merges.pairs.dedup();
    for (i, &(s, b)) in merges.pairs.iter().enumerate() {
        if i != 0 && i.is_multiple_of(POLL) && !merges.out.go_on() {
            return false;
        }
        let gave = merge_all(ix, st, s, b, sends, merges.out);
        if sends.stop || merges.out.stopped() {
            return false;
        }
        // Apply one restriction's local conclusions before the next. Transfer
        // the already charged allocation with the unprocessed suffix.
        if gave {
            if i + 1 < merges.pairs.len() {
                merges.pairs.drain(..=i);
                hs(st).merges = std::mem::take(&mut merges.pairs);
            }
            return true;
        }
    }
    drop(merges);
    let pending = PairBatch::take(&mut hs(st).pending, flush.out);
    flush_r3::<_, DEFER>(ix, st, &pending.pairs, sends, pending.out)
}

/// A batch of R3 extensions for one role. All its witnesses acquire the
/// same universal fillers. If A entails B, extending A therefore suffices
/// for both. Keep the original links for R4, counting, and later arrivals.
/// A new universal invalidates the entire selection at the next flush.
struct Witnesses<'a> {
    ix: &'a Index,
    subs: &'a super::saturate::Subs,
    links: &'a Small<(Role, Ex)>,
    prefix: &'a [(Role, Ex)],
    tail: &'a [(Role, Ex)],
}

fn proof_step(work: &mut usize, out: &impl Sink) -> Result<(), ()> {
    *work = work.wrapping_add(1);
    if work.is_multiple_of(POLL) && !out.proof_poll() {
        Err(())
    } else {
        Ok(())
    }
}

fn sort_core(core: &mut Vec<Ex>, work: &mut usize, out: &impl Sink) -> bool {
    if super::dl_rules::sort_polled_keys(core, &mut |_| proof_step(work, out)).is_err() {
        return false;
    }
    let mut end = 0;
    for i in 0..core.len() {
        if proof_step(work, out).is_err() {
            return false;
        }
        if core[i] != TOP && (end == 0 || core[i] != core[end - 1]) {
            core[end] = core[i];
            end += 1;
        }
    }
    core.truncate(end);
    true
}

#[inline]
fn proves(out: &impl Sink, a: Ex, b: Ex) -> bool {
    a == b
        || b == TOP
        || out.proven(a).is_some_and(|row| {
            !row.is_empty()
                && b >= row[0]
                && b <= row[row.len() - 1]
                && row.binary_search(&b).is_ok()
        })
}

/// Most common filler closures fit in a few dozen entries. A full
/// bucket sends new keys to the ordinary admitted set. No deletion
/// occurs, so a key in overflow always has a full bucket.
struct Common {
    buckets: [[Ex; 4]; 64],
    overflow: FxHashSet<Ex>,
}

impl Common {
    fn new() -> Self {
        Self {
            buckets: [[Ex::MAX; 4]; 64],
            overflow: FxHashSet::default(),
        }
    }

    fn bucket(e: Ex) -> usize {
        (e.wrapping_mul(0x9e37_79b9) >> 26) as usize
    }

    fn contains(&self, e: Ex) -> bool {
        (e != Ex::MAX && self.buckets[Self::bucket(e)].contains(&e)) || self.overflow.contains(&e)
    }

    fn insert(&mut self, e: Ex, scratch: &mut Scratch<'_, impl Sink>) -> Result<bool, ()> {
        if e != Ex::MAX {
            let bucket = &mut self.buckets[Self::bucket(e)];
            if bucket.contains(&e) {
                return Ok(false);
            }
            if let Some(slot) = bucket.iter_mut().find(|slot| **slot == Ex::MAX) {
                *slot = e;
                return Ok(true);
            }
        }
        let set = &mut self.overflow;
        if set.len() == set.capacity() {
            use super::dl_clause::{hash_table_bytes, next_hash_table_bytes};
            if set.contains(&e) {
                return Ok(false);
            }
            let old = hash_table_bytes(set.capacity(), size_of::<Ex>());
            let Some(next) = next_hash_table_bytes(set.capacity(), size_of::<Ex>()) else {
                scratch.out.speculative_overflow();
                return Err(());
            };
            if !scratch.admit(next) {
                return Err(());
            }
            set.try_reserve(1)
                .map_err(|_| scratch.out.speculative_overflow())?;
            scratch.out.release_data(old);
            scratch.bytes -= old;
        }
        Ok(set.insert(e))
    }
}

impl Witnesses<'_> {
    fn holds(&self, n: Ex, has: impl Fn(Ex) -> bool) -> bool {
        has(n) || matches!(self.ix.head(n).node, Node::Conj(a,b) if has(a)&&has(b))
    }

    /// An existential back to M is not a loop. It needs a *single*
    /// witness for every conjunct of M left after the common fillers.
    fn recursive(
        &self,
        me: Ex,
        r: Role,
        fs: &[Ex],
        work: &mut usize,
        out: &impl Sink,
    ) -> Result<bool, ()> {
        for &f in fs {
            proof_step(work, out)?;
            if !self.subs.contains(&f) {
                return Ok(false);
            }
        }
        if self.links.contains(&(r, me)) {
            return Ok(true);
        }
        let Some(core) = out.borrowed_core(me) else {
            return Ok(false);
        };
        let mut left = None;
        for &e in core {
            proof_step(work, out)?;
            if fs.binary_search(&e).is_err() && !proves(out, TOP, e) && left.replace(e).is_some() {
                return Ok(false);
            }
        }
        let Some(b) = left else { return Ok(true) };
        for &(s, a) in &self.links.list {
            proof_step(work, out)?;
            if r == s && proves(out, a, b) {
                return Ok(true);
            }
        }
        Ok(false)
    }

    fn select<S: Sink>(
        &self,
        r: Role,
        fs: &[Ex],
        flags: &mut [u8],
        sends: &mut Sends,
        work: &mut usize,
        out: &mut S,
    ) -> Result<bool, ()> {
        let me = sends.me;
        let recursive = self.recursive(me, r, fs, work, out)?;
        let own = self.links.contains(&(r, me));
        let sent = recursive && !own;
        if sent && !sends.me(Concl::Succ(r, me), out) {
            return Err(());
        }
        let mut scratch = Scratch::new(out);
        // Rank only matching, uncovered links. The first sixteen live
        // on the stack, even if other roles have many more links.
        let mut local = [(0, 0, 0); 16];
        let mut spill = Vec::new();
        let mut len = 0;
        for (i, &(s, n)) in self.prefix.iter().chain(self.tail).enumerate() {
            proof_step(work, scratch.out)?;
            if r != s {
                continue;
            }
            flags[i] = 1;
            let covered = if n == me {
                recursive
            } else {
                (recursive || own) && self.holds(n, |x| self.subs.contains(&x))
            };
            if covered {
                continue;
            }
            let rank = if n == me {
                usize::MAX
            } else {
                scratch.out.proven(n).map_or(0, <[Ex]>::len)
            };
            if len < local.len() {
                local[len] = (rank, n, i);
            } else {
                if spill.is_empty() {
                    spill = scratch.try_vec(self.prefix.len() + self.tail.len())?;
                    spill.extend_from_slice(&local);
                }
                spill.push((rank, n, i));
            }
            len += 1;
        }
        let ranked = if spill.is_empty() {
            &mut local[..len]
        } else {
            spill.as_mut_slice()
        };
        // A retained witness can cover later entries, never the converse.
        // This also breaks cycles between equivalent fillers.
        super::dl_rules::sort_polled(ranked, &mut |_| proof_step(work, scratch.out))?;
        // The eager extension also proves every told consequence of
        // the common fillers. Deferred states may be absent until a
        // late profile change, so only use this closure in eager runs.
        let mut common = Common::new();
        if ranked.len() > 1 && defer(self.ix).is_none() {
            let mut todo = Vec::new();
            for &f in fs {
                proof_step(work, scratch.out)?;
                if !scratch.push(&mut todo, f) {
                    return Err(());
                }
            }
            while let Some(e) = todo.pop() {
                proof_step(work, scratch.out)?;
                if !common.insert(e, &mut scratch)? {
                    continue;
                }
                for &t in self.ix.told_of(self.ix.head(e)) {
                    proof_step(work, scratch.out)?;
                    if !scratch.push(&mut todo, t) {
                        return Err(());
                    }
                }
                if let Node::Conj(a, b) = self.ix.head(e).node
                    && !(scratch.push(&mut todo, a) && scratch.push(&mut todo, b))
                {
                    return Err(());
                }
            }
            scratch.release_vec(todo);
        }
        // For sparse atomic batches index only the queried facts. The ranked
        // vector stays intact so every decision still has exactly the same
        // earlier witnesses. A conjunction must have a single supporter, so
        // keep the pairwise check for batches containing one. The current
        // context uses its live subsumers instead of its frozen proof row.
        const KEYS: usize = 4096;
        let mut indexed = (64..=KEYS).contains(&ranked.len()) && defer(self.ix).is_none();
        if indexed {
            for &(rank, n, _) in ranked.iter() {
                proof_step(work, scratch.out)?;
                if n != me
                    && (rank > 32
                        || n as usize >= self.ix.head_len()
                        || matches!(self.ix.head(n).node, Node::Conj(..)))
                {
                    indexed = false;
                    break;
                }
            }
        }
        // Coverage bits describe these keys, independently of link order.
        let mut keys = Vec::new();
        let mut covered = [0u64; KEYS / 64];
        if indexed {
            keys = scratch.try_vec(ranked.len())?;
            for &(_, n, _) in ranked.iter() {
                proof_step(work, scratch.out)?;
                keys.push(n);
            }
            sort_expression_ids(&mut keys, &mut |_| proof_step(work, scratch.out))?;
        }
        let mut any = false;
        let mut kept_me = false;
        let mut kept_other = false;
        // In pairwise mode compact the retained witnesses into the
        // consumed suffix. Read it backwards to preserve proof order.
        let mut start = ranked.len();
        'next: for pos in (0..ranked.len()).rev() {
            let (_, n, i) = ranked[pos];
            proof_step(work, scratch.out)?;
            if any && self.holds(n, |x| common.contains(x) || proves(scratch.out, TOP, x)) {
                continue;
            }
            if indexed {
                let j = keys.binary_search(&n).unwrap();
                // me ranks first, even when it is itself a conjunction.
                if (kept_me && self.holds(n, |x| self.subs.contains(&x)))
                    || (n == TOP && kept_other)
                    || covered[j / 64] & (1 << (j % 64)) != 0
                {
                    continue;
                }
                if n == me {
                    kept_me = true;
                } else {
                    kept_other = true;
                    covered[j / 64] |= 1 << (j % 64);
                    for e in scratch.out.proven(n).unwrap_or_default() {
                        proof_step(work, scratch.out)?;
                        if let Ok(j) = keys.binary_search(e) {
                            covered[j / 64] |= 1 << (j % 64);
                        }
                    }
                }
            } else {
                for &(_, a, _) in ranked[start..].iter().rev() {
                    proof_step(work, scratch.out)?;
                    if self.holds(n, |x| {
                        if a == me {
                            self.subs.contains(&x)
                        } else {
                            proves(scratch.out, a, x)
                        }
                    }) {
                        continue 'next;
                    }
                }
                start -= 1;
                ranked[start] = ranked[pos];
            }
            any = true;
            for &f in fs {
                proof_step(work, scratch.out)?;
                if !(if n == me {
                    self.subs.contains(&f)
                } else {
                    proves(scratch.out, n, f)
                }) {
                    flags[i] = 2;
                    break;
                }
            }
        }
        Ok(sent)
    }
}

/// Intersect each proof row with the sorted fillers once. Each bit names
/// an earlier filler that implies this entry. Only live supporters count,
/// since a later filler may have displaced one with an incomplete proof row.
/// This preserves the pairwise algorithm's choice even on cycles.
fn compact_fillers<const WORDS: usize, const N: usize>(
    ix: &Index,
    fs: &mut [Ex],
    work: &mut usize,
    out: &impl Sink,
) -> Result<usize, ()> {
    debug_assert!(fs.len() <= N && N == 64 * WORDS);
    let mut supporters = [[0u64; WORDS]; N];
    let mut live = [0u64; WORDS];
    let mut nominal = [0u64; WORDS];
    let mut present = 0u64;
    for &v in fs.iter() {
        proof_step(work, out)?;
        present |= 1u64 << (v % 64);
    }
    for (i, &v) in fs.iter().enumerate() {
        proof_step(work, out)?;
        let bit = 1u64 << (i % 64);
        if v == TOP {
            continue;
        }
        if matches!(ix.head(v).node, Node::Nominal(_)) {
            nominal[i / 64] |= bit;
        } else if (0..WORDS).any(|w| supporters[i][w] & live[w] != 0) || proves(out, TOP, v) {
            continue;
        }
        let row = out.proven(v).unwrap_or_default();
        let mut hit = |j: usize| {
            if j < i {
                live[j / 64] &= !(1u64 << (j % 64)) | nominal[j / 64];
            } else {
                supporters[j][i / 64] |= bit;
            }
        };
        if row.len() <= fs.len() * 2 {
            for &e in row {
                proof_step(work, out)?;
                // The signature rejects misses only. Resolve all collisions.
                if present & (1u64 << (e % 64)) != 0
                    && let Ok(j) = fs.binary_search(&e)
                {
                    hit(j);
                }
            }
        } else {
            for (j, e) in fs.iter().enumerate() {
                proof_step(work, out)?;
                if row.binary_search(e).is_ok() {
                    hit(j);
                }
            }
        }
        live[i / 64] |= bit;
    }
    let mut end = 0;
    for (w, mut live) in live.into_iter().enumerate() {
        while live != 0 {
            proof_step(work, out)?;
            fs[end] = fs[w * 64 + live.trailing_zeros() as usize];
            end += 1;
            live &= live - 1;
        }
    }
    Ok(end)
}

/// Counts replace the quadratic supporter bitmap for wide sparse batches.
/// Each accepted row contributes one vote per proved filler. When a later
/// row displaces it, replay just that row to retract its votes. In particular
/// an incomplete proof of A -> B -> C must not be treated as A -> C.
/// The fixed workspace bounds stack use and never changes pool admission.
#[inline(never)]
fn sparse_fillers(
    ix: &Index,
    fs: &mut [Ex],
    work: &mut usize,
    out: &impl Sink,
) -> Result<Option<usize>, ()> {
    const MAX: usize = 4096;
    if fs.len() > MAX {
        return Ok(None);
    }
    let mut entries = 0usize;
    for &v in fs.iter() {
        proof_step(work, out)?;
        entries = entries.saturating_add(out.proven(v).map_or(0, <[Ex]>::len));
        if entries > fs.len() * 32 {
            return Ok(None);
        }
    }
    let mut votes = [0u16; MAX];
    let mut live = [false; MAX];
    for (i, &v) in fs.iter().enumerate() {
        proof_step(work, out)?;
        if v == TOP
            || (!matches!(ix.head(v).node, Node::Nominal(_))
                && (votes[i] != 0 || proves(out, TOP, v)))
        {
            continue;
        }
        live[i] = true;
        for &e in out.proven(v).unwrap_or_default() {
            proof_step(work, out)?;
            let Ok(j) = fs.binary_search(&e) else {
                continue;
            };
            if j > i {
                votes[j] += 1;
            } else if j < i && live[j] && !matches!(ix.head(e).node, Node::Nominal(_)) {
                live[j] = false;
                for &old in out.proven(e).unwrap_or_default() {
                    proof_step(work, out)?;
                    if old > v
                        && let Ok(k) = fs.binary_search(&old)
                    {
                        votes[k] -= 1;
                    }
                }
            }
        }
    }
    let mut end = 0;
    for i in 0..fs.len() {
        proof_step(work, out)?;
        if live[i] {
            fs[end] = fs[i];
            end += 1;
        }
    }
    Ok(Some(end))
}

// For one worker and one frozen proof table the same raw fillers give
// the same sorted, pruned result, regardless of the successor role.
// A slot collision costs a miss. Always compare the entire input before
// using a hit, and invalidate the old result before sorting on a miss.
pub(super) const FILLER_SLOTS: usize = 256;
pub(super) const FILLER_BYTES: usize = FILLER_SLOTS * size_of::<FillerEntry>();

#[derive(Clone)]
pub(super) struct FillerEntry {
    input: [Ex; 256],
    result: [Ex; 256],
    len: usize,
    end: usize,
}

impl Default for FillerEntry {
    fn default() -> Self {
        Self {
            input: [0; 256],
            result: [0; 256],
            len: 0,
            end: 0,
        }
    }
}

impl FillerEntry {
    fn slot(fs: &[Ex]) -> usize {
        let n = fs.len();
        let sample = fs[0].wrapping_mul(7)
            ^ fs[n / 2].wrapping_mul(37)
            ^ fs[n - 1].wrapping_mul(59)
            ^ n as u32;
        (sample.wrapping_mul(0x9E37_79B9) >> (32 - FILLER_SLOTS.ilog2())) as usize
    }

    fn lookup(&mut self, fs: &mut [Ex]) -> Option<usize> {
        if self.len == fs.len() && self.input[..self.len] == *fs {
            fs[..self.end].copy_from_slice(&self.result[..self.end]);
            return Some(self.end);
        }
        self.len = 0;
        self.input[..fs.len()].copy_from_slice(fs);
        None
    }

    fn finish(&mut self, len: usize, result: &[Ex]) {
        self.result[..result.len()].copy_from_slice(result);
        self.len = len;
        self.end = result.len();
    }
}

/// Exact set of applicable universal roles in one frozen flush. Bits
/// identify positions, so two different role IDs never alias by modulo.
fn applicable_roles(
    r: Role,
    sup: &[Role],
    universals: &[Role],
    work: &mut usize,
    out: &impl Sink,
) -> Result<u32, ()> {
    debug_assert!(universals.len() <= 32);
    let mut mask = 0;
    for (i, &s) in universals.iter().enumerate() {
        // Carry the same count into filler collection. Polling before the
        // entire mask could leave almost two intervals between polls.
        proof_step(work, out)?;
        if role_sub_sup(r, sup, s) {
            mask |= 1 << i;
        }
    }
    Ok(mask)
}

fn flush_r3<S: Sink, const DEFER: bool>(
    ix: &Index,
    st: &mut State,
    pending: &[(Role, Ex)],
    sends: &mut Sends,
    out: &mut S,
) -> bool {
    let mut sent = false;
    let real = st.real;
    let bottom = st.bottom;
    let back = &st.back;
    let h = &mut st.extra.as_mut().expect("the context's Horn state").horn;
    let was_dirty = h.dirty;
    let prev_alls = h.flushed_alls as usize;
    let prev_holders = h.flushed_holders as usize;
    let prev_succ = h.flushed_succ as usize;
    // Read the original successor order directly. Only a dominating sort
    // has a separate live prefix and unsorted tail.
    let dom = h.dom.as_deref().filter(|_| dominates(ix));
    let (prefix, tail): (&[_], &[_]) = if !was_dirty {
        (pending, &[])
    } else if let Some(d) = dom {
        (&d.live, &h.succ.list[d.sorted..])
    } else {
        (&h.succ.list, &[])
    };
    h.dirty = false;
    // the fillers of the universals that apply to each role of the successors
    let roles = &ix.roles;
    let use_nom_fast = real && !bottom;
    let mut scratch = Scratch::new(out);
    let mut nom_fs: Vec<Ex> = Vec::new();
    // a short list for the few roles of most contexts, and a map beyond them
    let mut few: Vec<(Role, Vec<Ex>)> = Vec::new();
    let mut many: FxHashMap<Role, Vec<Ex>> = FxHashMap::default();
    let hi = ix.horn.as_deref();
    let mut scan_work = st.r3.reads();
    // In an eager terminology the core and proof rows of a successor
    // are fixed. On the next dirty flush only a new universal on a
    // superrole can change the fillers. A signature collision merely
    // repeats the old work. Pending links are outside the saved prefix.
    // The same holds with assertion roots only. Becoming real cannot
    // switch a successor to named delivery when no core contains a nominal.
    let track = was_dirty
        && !DEFER
        && !dominates(ix)
        && (!ix.has_individuals() || hi.is_some_and(|h| h.is(TOP, HornIx::ROOTS_ONLY)));
    let mut touched = 0u64;
    if track && prev_succ != 0 {
        for &(r, _) in &h.alls[prev_alls..] {
            if proof_step(&mut scan_work, scratch.out).is_err() {
                return false;
            }
            touched |= 1 << (r % 64);
        }
        if let Some(hi) = hi {
            for &hd in &h.holders[prev_holders..] {
                if proof_step(&mut scan_work, scratch.out).is_err() {
                    return false;
                }
                for &r in hi.blocks.r3_roles_by_id(hi.blocks.id_of(hd)) {
                    if proof_step(&mut scan_work, scratch.out).is_err() {
                        return false;
                    }
                    touched |= 1 << (r % 64);
                }
            }
        }
    }
    let collect_fillers = |r: Role,
                           scan_work: &mut usize,
                           scratch: &mut Scratch<'_, S>|
     -> Option<Vec<Ex>> {
        // Collect the common case on the stack. Charge one exact allocation
        // for the result after deduplication instead of repeatedly growing a
        // shared reservation for a short-lived list. A longer run spills to
        // the ordinary pre-admitted vector.
        let mut local = [0; 256];
        let mut used = 0;
        let mut spill = Vec::new();
        let mut add = |a, scratch: &mut Scratch<'_, S>| {
            if used < local.len() {
                local[used] = a;
                used += 1;
            } else {
                if spill.is_empty() {
                    if !scratch.admit(2 * size_of_val(&local)) {
                        return false;
                    }
                    spill = Vec::with_capacity(2 * local.len());
                    for chunk in local.chunks(POLL) {
                        if !scratch.out.proof_poll() {
                            return false;
                        }
                        spill.extend_from_slice(chunk);
                    }
                    if !scratch.out.proof_poll() {
                        return false;
                    }
                }
                if !scratch.push(&mut spill, a) {
                    return false;
                }
            }
            true
        };
        for &(s, a) in &h.alls {
            proof_step(scan_work, scratch.out).ok()?;
            if roles.sub(r, s) && !add(a, scratch) {
                return None;
            }
        }
        if let Some(hi) = hi
            && !h.holders.is_empty()
        {
            let r_sup = roles.sup.get(r as usize).map_or(&[][..], Vec::as_slice);
            for &hd in &h.holders {
                proof_step(scan_work, scratch.out).ok()?;
                let bid = hi.blocks.id_of(hd);
                let r3 = hi.blocks.r3_by_id(bid);
                if r3.is_empty() {
                    continue;
                }
                // Blocks are sorted by role. A homogeneous block
                // needs one role test regardless of its filler count.
                if r3[0].0 == r3[r3.len() - 1].0 {
                    if role_sub_sup(r, r_sup, r3[0].0) {
                        for &(_, a) in r3 {
                            proof_step(scan_work, scratch.out).ok()?;
                            if !add(a, scratch) {
                                return None;
                            }
                        }
                    }
                    continue;
                }
                let sparse = r3.len() > 16 && r3.len() > (r_sup.len() + 1) * 4;
                // Preserve self-first sparse order when a superrole sorts
                // before the incoming role.
                if (!sparse || r_sup.first().is_none_or(|&s| s >= r))
                    && let Some(mask) = scratch.out.r3_mask(bid, r)
                {
                    if !super::horn::visit_mask::<POLL>(r3, mask, scan_work, |event| match event {
                        Some(a) => add(a, scratch),
                        None => scratch.out.proof_poll(),
                    }) {
                        return None;
                    }
                } else if sparse {
                    for s in std::iter::once(r).chain(r_sup.iter().copied().filter(|&s| s != r)) {
                        *scan_work += 1;
                        if (*scan_work).is_multiple_of(POLL) && !scratch.out.proof_poll() {
                            return None;
                        }
                        if s < r3[0].0 || s > r3[r3.len() - 1].0 {
                            continue;
                        }
                        let start = r3.partition_point(|&(role, _)| role < s);
                        for &(role, a) in &r3[start..] {
                            if role != s {
                                break;
                            }
                            *scan_work += 1;
                            if (*scan_work).is_multiple_of(POLL) && !scratch.out.proof_poll() {
                                return None;
                            }
                            if !add(a, scratch) {
                                return None;
                            }
                        }
                    }
                } else {
                    for &(s, a) in r3 {
                        *scan_work += 1;
                        if (*scan_work).is_multiple_of(POLL) && !scratch.out.proof_poll() {
                            return None;
                        }
                        if role_sub_sup(r, r_sup, s) && !add(a, scratch) {
                            return None;
                        }
                    }
                }
            }
        }
        let fs = if spill.is_empty() {
            &mut local[..used]
        } else {
            spill.as_mut_slice()
        };
        // Only the bounded stack path uses the worker cache. Until
        // proofs are frozen a subsequent flush can prune differently.
        let mut memo = None;
        if (8..=256).contains(&fs.len()) && defer(ix).is_none() && scratch.out.proven(TOP).is_some()
        {
            let slot = FillerEntry::slot(fs);
            if let Some(entry) = scratch.out.filler_entry(slot) {
                if let Some(end) = entry.lookup(fs) {
                    if !scratch.out.proof_poll() || !scratch.admit(end * size_of::<Ex>()) {
                        return None;
                    }
                    return Some(fs[..end].to_vec());
                }
                memo = Some((slot, fs.len()));
            }
        }
        let mut end = fs.len();
        if fs.len() > 1 {
            // The stack buffer bounds one in-place sort. A spill can be
            // arbitrarily long and must poll inside the partition loops.
            if fs.len() <= 256 {
                if !scratch.out.proof_poll() {
                    return None;
                }
                fs.sort_unstable();
            } else {
                sort_expression_ids(fs, &mut |_| proof_step(scan_work, scratch.out)).ok()?;
            }
            end = 1;
            for i in 1..fs.len() {
                proof_step(scan_work, scratch.out).ok()?;
                if fs[i] != fs[end - 1] {
                    fs[end] = fs[i];
                    end += 1;
                }
            }
        }
        let prune = end != 0 && defer(ix).is_none() && scratch.out.proven(TOP).is_some();
        if prune && (8..=64).contains(&end) {
            end = compact_fillers::<1, 64>(ix, &mut fs[..end], scan_work, scratch.out).ok()?;
        } else if prune && (65..=256).contains(&end) {
            end = compact_fillers::<4, 256>(ix, &mut fs[..end], scan_work, scratch.out).ok()?;
        } else if prune
            && end > 256
            && let Some(len) = sparse_fillers(ix, &mut fs[..end], scan_work, scratch.out).ok()?
        {
            end = len;
        } else if prune {
            let mut out_len = 0usize;
            'antichain: for i in 0..end {
                let v = fs[i];
                proof_step(scan_work, scratch.out).ok()?;
                let is_nom = matches!(ix.head(v).node, Node::Nominal(_));
                if v == TOP || (!is_nom && proves(scratch.out, TOP, v)) {
                    continue;
                }
                if !is_nom {
                    for &prev in &fs[..out_len] {
                        proof_step(scan_work, scratch.out).ok()?;
                        if proves(scratch.out, prev, v) {
                            continue 'antichain;
                        }
                    }
                }
                if scratch.out.proven(v).is_some_and(|r| !r.is_empty()) {
                    let mut w = 0usize;
                    for j in 0..out_len {
                        proof_step(scan_work, scratch.out).ok()?;
                        let prev = fs[j];
                        if !matches!(ix.head(prev).node, Node::Nominal(_))
                            && proves(scratch.out, v, prev)
                        {
                            continue;
                        }
                        fs[w] = prev;
                        w += 1;
                    }
                    out_len = w;
                }
                fs[out_len] = v;
                out_len += 1;
            }
            end = out_len;
        }
        if let Some((slot, len)) = memo
            && let Some(entry) = scratch.out.filler_entry(slot)
        {
            entry.finish(len, &fs[..end]);
        }
        if !spill.is_empty() {
            spill.truncate(end);
            return Some(spill);
        }
        if end == 0 {
            return Some(Vec::new());
        }
        if !scratch.admit(end * size_of::<Ex>()) {
            return None;
        }
        if end == 1 {
            return Some(vec![local[0]]);
        }
        let mut result = Vec::with_capacity(end);
        for &a in &local[..end] {
            proof_step(scan_work, scratch.out).ok()?;
            result.push(a);
        }
        Some(result)
    };
    // With many holders and few universal roles, distinct successor
    // roles can induce exactly the same filler set. Only the raw list
    // is shared. Deferral, witness selection and delivery retain r.
    let by_mask = (1..=32).contains(&h.all_roles.len())
        && h.holders.len() + h.alls.len() >= 4 * h.all_roles.len();
    let mut last = None;
    let mut selected = Vec::new();
    for (idx, &(r, n)) in prefix.iter().chain(tail).enumerate() {
        if idx != 0 && idx.is_multiple_of(POLL) && !scratch.out.go_on() {
            return false;
        }
        if track && idx < prev_succ && touched & (1 << (r % 64)) == 0 {
            let mut matched = false;
            for &sup in roles.sup.get(r as usize).map_or(&[][..], Vec::as_slice) {
                if proof_step(&mut scan_work, scratch.out).is_err() {
                    return false;
                }
                if touched & (1 << (sup % 64)) != 0 {
                    matched = true;
                    break;
                }
            }
            if !matched {
                continue;
            }
        }
        if !was_dirty && dom.is_some_and(|d| d.dominated.contains(&(r, n))) {
            continue;
        }
        if use_nom_fast && matches!(ix.head(n).node, Node::Nominal(_)) {
            let (start_all, start_holder) = if was_dirty && !dominates(ix) && idx < prev_succ {
                (prev_alls, prev_holders)
            } else {
                (0, 0)
            };
            nom_fs.clear();
            let mut has_other_nom = false;
            for &(s, a) in &h.alls[start_all..] {
                scan_work += 1;
                if scan_work.is_multiple_of(POLL) && !scratch.out.go_on() {
                    return false;
                }
                if roles.sub(r, s) && a != TOP && a != n {
                    if matches!(ix.head(a).node, Node::Nominal(_)) {
                        has_other_nom = true;
                        break;
                    }
                    match r4_covers_poll(ix, back, s, a, n, &mut scan_work, scratch.out) {
                        Some(true) => {}
                        Some(false) => {
                            if !scratch.push(&mut nom_fs, a) {
                                return false;
                            }
                        }
                        None => return false,
                    }
                }
            }
            if !has_other_nom
                && let Some(hi) = hi
                && start_holder < h.holders.len()
            {
                let r_sup = roles.sup.get(r as usize).map_or(&[][..], Vec::as_slice);
                'nom_holders: for &hd in &h.holders[start_holder..] {
                    for &(s, a) in hi.blocks.r3_of(hd) {
                        scan_work += 1;
                        if scan_work.is_multiple_of(POLL) && !scratch.out.go_on() {
                            return false;
                        }
                        if role_sub_sup(r, r_sup, s) && a != TOP && a != n {
                            if matches!(ix.head(a).node, Node::Nominal(_)) {
                                has_other_nom = true;
                                break 'nom_holders;
                            }
                            match r4_covers_poll(ix, back, s, a, n, &mut scan_work, scratch.out) {
                                Some(true) => {}
                                Some(false) => {
                                    if !scratch.push(&mut nom_fs, a) {
                                        return false;
                                    }
                                }
                                None => return false,
                            }
                        }
                    }
                }
            }
            if !has_other_nom {
                if nom_fs.is_empty() {
                    scan_work += 1;
                    if scan_work.is_multiple_of(POLL) && !scratch.out.go_on() {
                        return false;
                    }
                    continue;
                }
                if nom_fs.len() > 1 {
                    nom_fs.sort_unstable();
                    nom_fs.dedup();
                }
                send_named(n, &nom_fs, sends, scratch.out);
                sent = true;
                if sends.stop {
                    return false;
                }
                continue;
            }
        }
        let key = if by_mask {
            let mask = match last {
                Some((role, mask)) if role == r => mask,
                _ => {
                    let sup = roles.sup.get(r as usize).map_or(&[][..], Vec::as_slice);
                    let Ok(mask) =
                        applicable_roles(r, sup, &h.all_roles, &mut scan_work, scratch.out)
                    else {
                        return false;
                    };
                    last = Some((r, mask));
                    mask
                }
            };
            if mask == 0 {
                continue;
            }
            mask
        } else {
            r
        };
        if few.len() == 8 && !few.iter().any(|(role, _)| *role == key) {
            for (role, fs) in few.drain(..) {
                if !scratch.insert_fillers(&mut many, role, fs) {
                    return false;
                }
            }
        }
        let fs = if many.is_empty() {
            if let Some(at) = few.iter().position(|(role, _)| *role == key) {
                &few[at].1
            } else {
                let Some(v) = collect_fillers(r, &mut scan_work, &mut scratch) else {
                    return false;
                };
                if !scratch.push(&mut few, (key, v)) {
                    return false;
                }
                &few[few.len() - 1].1
            }
        } else {
            if !many.contains_key(&key) {
                let Some(v) = collect_fillers(r, &mut scan_work, &mut scratch) else {
                    return false;
                };
                if !scratch.insert_fillers(&mut many, key, v) {
                    return false;
                }
            }
            &many[&key]
        };
        if !fs.is_empty()
            // Returning to a seeded query would import existential constraints
            // that the recursive witness proof cannot see in the named core.
            && !st.r3.seeded()
            && hi.is_some_and(|h| h.share_successors)
            && scratch.out.proven(TOP).is_some()
        {
            if selected.is_empty() {
                let count = prefix.len() + tail.len();
                if !scratch.admit(count) {
                    return false;
                }
                selected = vec![0u8; count];
            }
            if selected[idx] == 0 {
                let batch = Witnesses {
                    ix,
                    subs: &st.subs,
                    links: &h.succ,
                    prefix,
                    tail,
                };
                match batch.select(r, fs, &mut selected, sends, &mut scan_work, scratch.out) {
                    Ok(gave) => sent |= gave,
                    Err(()) => return false,
                }
            }
            if selected[idx] == 1 {
                continue;
            }
        }
        sent |= extend::<_, DEFER>(ix, real, fs, (r, n), &mut scan_work, sends, scratch.out);
        // a run that stopped keeps nothing of the flush
        if sends.stop || scratch.out.stopped() {
            return false;
        }
    }
    st.r3.carry(scan_work);
    if (track || (use_nom_fast && was_dirty && !dominates(ix))) && !scratch.out.stopped() {
        h.flushed_alls = h.alls.len() as u32;
        h.flushed_holders = h.holders.len() as u32;
        h.flushed_succ = h.succ.list.len() as u32;
    }
    sent
}

/// Repeated profile notifications and R5 counts may all name the same pair.
/// Check for a duplicate before growing a full retained buffer.
fn queue_pair<S: Sink>(v: &mut Vec<(Role, Ex)>, pair: (Role, Ex), out: &mut S) -> bool {
    if v.len() == v.capacity() {
        for chunk in v.chunks(POLL) {
            if !out.go_on() {
                return false;
            }
            if chunk.contains(&pair) {
                return true;
            }
        }
    }
    preadmit_vec_push(v, pair, out)
}

/// A taken queue keeps its capacity charge through the last read, including
/// early exits and unwinding. Moving its suffix back transfers that charge.
struct PairBatch<'a, S: Sink> {
    pairs: Vec<(Role, Ex)>,
    out: &'a mut S,
}

impl<'a, S: Sink> PairBatch<'a, S> {
    fn take(pairs: &mut Vec<(Role, Ex)>, out: &'a mut S) -> Self {
        Self {
            pairs: std::mem::take(pairs),
            out,
        }
    }
}

impl<S: Sink> Drop for PairBatch<'_, S> {
    fn drop(&mut self) {
        let bytes = self.pairs.capacity() * std::mem::size_of::<(Role, Ex)>();
        if bytes != 0 {
            drop(std::mem::take(&mut self.pairs));
            self.out.release_data(bytes);
        }
    }
}

/// Pre-admits any moving-reallocation overlap of `v` into `out` before pushing `item`.
/// Returns `false` without allocating when admission refuses or capacity overflows.
#[inline]
fn preadmit_vec_push<T, S: Sink>(v: &mut Vec<T>, item: T, out: &mut S) -> bool {
    let old_cap = v.capacity();
    if v.len() == old_cap {
        let Some(next_cap) = (if old_cap == 0 {
            Some(4)
        } else {
            old_cap.checked_mul(2)
        }) else {
            out.speculative_overflow();
            return false;
        };
        // The old capacity is already charged. Reserve the full new
        // allocation while it can overlap the old one.
        let Some(overlap) = next_cap.checked_mul(std::mem::size_of::<T>()) else {
            out.speculative_overflow();
            return false;
        };
        if !out.admit_data(overlap) {
            return false;
        }
        if v.try_reserve_exact(next_cap - old_cap).is_err() {
            out.release_data(overlap);
            out.speculative_overflow();
            return false;
        }
        let new_cap = v.capacity();
        let kept = new_cap.saturating_sub(old_cap) * std::mem::size_of::<T>();
        if kept > overlap {
            out.keep_data(kept - overlap);
        } else if overlap > kept {
            out.release_data(overlap - kept);
        }
    }
    v.push(item);
    true
}

/// The context derives `d`, a holder with a precomputed block of pure universals:
/// appends `d` to `HornSt::holders` (pre-admitting any vector growth), delivers R4 on
/// the immediate path (or arms `out.defer()` for batched `flush_links`), updates
/// `all_roles` (pre-admitting growth and polling cancellation every 32 scan steps), and
/// marks `dirty` when any existing successor matches a block R3 role.
pub fn holder_block<S: Sink>(ix: &Index, hi: &HornIx, st: &mut State, d: Ex, out: &mut S) {
    let bid = hi.blocks.id_of(d);
    if bid == 0 {
        return;
    }
    let r4 = hi.blocks.r4_by_id(bid);
    let r3 = hi.blocks.r3_by_id(bid);
    if r4.is_empty() && r3.is_empty() {
        return;
    }
    // Pre-admit `Box<Extra>` and moving-reallocation overlap of `h.holders` before pushing `d`.
    if st.extra.is_none() {
        if !out.admit_data(std::mem::size_of::<super::saturate::Extra>()) {
            return;
        }
        st.extra = Some(Box::default());
    }
    {
        let h = &mut st.extra.as_mut().expect("the context's Horn state").horn;
        debug_assert!(
            !h.holders.contains(&d),
            "a block-bearing holder derived twice in one context"
        );
        if !preadmit_vec_push(&mut h.holders, d, out) {
            return;
        }
    }
    let roles = &ix.roles;
    if !r4.is_empty() && !out.defer() && !st.back.is_empty() {
        let mut work = 0usize;
        for (r, srcs) in &st.back {
            let r_sup = roles.sup.get(*r as usize).map_or(&[][..], Vec::as_slice);
            for &(inv_s, a) in r4 {
                work += 1;
                if work.is_multiple_of(POLL) && !out.go_on() {
                    return;
                }
                if role_sub_sup(*r, r_sup, inv_s) {
                    for &e in &srcs.list {
                        out.send(e, Concl::Sub(a));
                    }
                }
            }
        }
    }
    if r3.is_empty() {
        return;
    }
    let r3_roles = hi.blocks.r3_roles_by_id(bid);
    let real = st.real;
    let bottom = st.bottom;
    let back = &st.back;
    let h = &mut st.extra.as_mut().expect("the context's Horn state").horn;
    let existing_len = h.all_roles.len();
    let mut role_work = 0usize;
    for &s in r3_roles {
        role_work += 1;
        if role_work.is_multiple_of(32) && !out.proof_poll() {
            return;
        }
        let mut present = false;
        for &existing in &h.all_roles[..existing_len] {
            role_work += 1;
            if role_work.is_multiple_of(32) && !out.proof_poll() {
                return;
            }
            if existing == s {
                present = true;
                break;
            }
        }
        if !present && !preadmit_vec_push(&mut h.all_roles, s, out) {
            return;
        }
    }
    if !h.dirty && !h.succ.list.is_empty() {
        let nom_fast = real && !bottom;
        let mut work = 0usize;
        let mut needs = false;
        'succs: for &(r, n) in &h.succ.list {
            work += 1;
            if work.is_multiple_of(POLL) && !out.proof_poll() {
                return;
            }
            let r_sup = roles.sup.get(r as usize).map_or(&[][..], Vec::as_slice);
            let mut matched_role = false;
            for &s in r3_roles {
                work += 1;
                if work.is_multiple_of(32) && !out.proof_poll() {
                    return;
                }
                if role_sub_sup(r, r_sup, s) {
                    matched_role = true;
                    break;
                }
            }
            if !matched_role {
                continue;
            }
            if nom_fast && matches!(ix.head(n).node, Node::Nominal(_)) {
                for &(s, a) in r3 {
                    work += 1;
                    if work.is_multiple_of(POLL) && !out.proof_poll() {
                        return;
                    }
                    if role_sub_sup(r, r_sup, s) && a != TOP && a != n {
                        match r4_covers_poll(ix, back, s, a, n, &mut work, out) {
                            Some(true) => continue,
                            Some(false) => {
                                needs = true;
                                break 'succs;
                            }
                            None => return,
                        }
                    }
                }
            } else {
                needs = true;
                break 'succs;
            }
        }
        if needs {
            h.dirty = true;
        }
    }
}

/// The context derives `∀s.a`: R4 to the predecessors, and R3 to the successors.
pub fn forall<S: Sink>(ix: &Index, _me: Ex, st: &mut State, s: Role, a: Ex, out: &mut S) {
    let roles = &ix.roles;
    if let Some(i) = roles.inv(s) {
        st.props.push((i, a));
        if !out.defer() {
            for (r, srcs) in &st.back {
                if roles.sub(*r, i) {
                    for &e in &srcs.list {
                        out.send(e, Concl::Sub(a));
                    }
                }
            }
        }
    }
    // R3 passes over a filler that changes no successor
    if absorbed(ix, a) {
        return;
    }
    let real = st.real;
    let bottom = st.bottom;
    let back = &st.back;
    let h = &mut st.extra.get_or_insert_with(Box::default).horn;
    // the rule runs once for each universal the context derives, whose node is the only
    // one of its role and filler, so the list holds it already only when it came twice
    debug_assert!(
        !h.alls.contains(&(s, a)),
        "a universal that the context derived twice"
    );
    h.alls.push((s, a));
    if !h.all_roles.contains(&s) {
        h.all_roles.push(s);
    }
    if !h.dirty {
        let nom_fast = real && !bottom;
        let inv_s = if nom_fast && !back.is_empty() && !matches!(ix.head(a).node, Node::Nominal(_))
        {
            roles.inv(s)
        } else {
            None
        };
        let mut work = 0usize;
        let mut needs = false;
        for &(r, n) in &h.succ.list {
            work += 1;
            if work.is_multiple_of(POLL) && !out.go_on() {
                return;
            }
            if !roles.sub(r, s) {
                continue;
            }
            if nom_fast && matches!(ix.head(n).node, Node::Nominal(_)) {
                if a == TOP {
                    continue;
                }
                if let Some(i) = inv_s {
                    match back_has_poll(roles, back, n, i, &mut work, out) {
                        Some(true) => continue,
                        Some(false) => {}
                        None => return,
                    }
                }
            }
            needs = true;
            break;
        }
        if needs {
            h.dirty = true;
        }
    }
}

/// The context derives `≤1 s.b`: R5 over its successors and R6 over its predecessors,
/// and at a singular context the predecessors it counts learn so, and R7 runs.
pub fn at_most<S: Sink>(ix: &Index, me: Ex, st: &mut State, s: Role, b: Ex, out: &mut S) {
    if top_atmost(ix).binary_search(&(s, b)).is_ok() {
        return;
    }
    let h = hs(st);
    if h.atmost.contains(&(s, b)) {
        return;
    }
    h.atmost.push((s, b));
    if !queue_pair(&mut h.merges, (s, b), out) {
        return;
    }
    sync(ix, st, out);
    let k = members(ix, st, s, b);
    let ps = preds(ix, st, s, b);
    if !k.is_empty() && !ps.is_empty() {
        let mut told = Told::take(ix, st);
        for (m, r1) in ps {
            for &x in &k {
                identify(ix, me, st, &mut told, m, r1, x, out);
            }
        }
        told.put(st, out);
    }
    counted_full(ix, me, st, None, out);
}

/// A successor that `≤1 s.b` counts is new: R5 at the end of the activation, and R6
/// with every predecessor.
fn counted<S: Sink>(ix: &Index, me: Ex, st: &mut State, s: Role, b: Ex, x: Member, out: &mut S) {
    if !queue_pair(&mut hs(st).merges, (s, b), out) {
        return;
    }
    let ps = preds(ix, st, s, b);
    if ps.is_empty() {
        return;
    }
    let mut told = Told::take(ix, st);
    for (m, r1) in ps {
        identify(ix, me, st, &mut told, m, r1, x, out);
    }
    told.put(st, out);
}

/// R5 at the end of an activation: every successor that `≤1 s.b` counts is one, so each
/// link goes to the conjunction of all of them at once. Merging them two at a time would
/// make a context for every subset on the way, since each merged successor is counted
/// again and merges with the rest. A loop makes each successor the instance itself. The
/// answer is whether it sent a conclusion to the context.
fn merge_all<S: Sink>(
    ix: &Index,
    st: &mut State,
    s: Role,
    b: Ex,
    sends: &mut Sends,
    out: &mut S,
) -> bool {
    let roles = &ix.roles;
    let k = members(ix, st, s, b);
    if k.len() < 2 {
        return false;
    }
    let looped = k.iter().any(|m| matches!(m, Member::Loop(_)));
    let links: Vec<(Role, Ex)> = k
        .iter()
        .filter_map(|m| match *m {
            Member::Link(r, n) => Some((r, n)),
            Member::Loop(_) => None,
        })
        .collect();
    if !roles.clash.is_empty() {
        let mut work = 0usize;
        let mut poll = |w: usize| {
            let before = work;
            work = work.saturating_add(w);
            before / POLL == work / POLL || out.go_on()
        };
        for (i, &(r1, _)) in links.iter().enumerate() {
            for &(r2, _) in &links[..i] {
                if !poll(1) {
                    return false;
                }
                if r1 != r2 {
                    let Some(clashes) = roles.clashes_polled(r1, r2, &mut poll) else {
                        return false;
                    };
                    if clashes {
                        return sends.me(Concl::Sub(BOTTOM), out);
                    }
                }
            }
        }
    }
    if looped {
        // each successor is the instance itself
        let mut core = Vec::new();
        for &(r, n) in &links {
            out.core(ix, n, &mut core);
            for &m in &core {
                if !sends.me(Concl::Sub(m), out) {
                    return false;
                }
            }
            if !sends.me(Concl::Loop(r), out) {
                return false;
            }
        }
        return !links.is_empty();
    }
    if links.len() < 2 {
        return false;
    }
    let mut cores: Vec<Vec<Ex>> = Vec::with_capacity(links.len());
    let mut u: Vec<Ex> = Vec::new();
    for &(_, n) in &links {
        let mut c = Vec::new();
        out.core(ix, n, &mut c);
        u.extend_from_slice(&c);
        cores.push(c);
    }
    u.sort_unstable();
    u.dedup();
    // every member already holds the union, which may be empty when they hold only ⊤
    if cores.iter().all(|c| *c == u) {
        return false;
    }
    let a = named(ix, st.real, &u);
    let m = match a {
        Some(a) => {
            send_named(a, &u, sends, out);
            if sends.stop {
                return false;
            }
            a
        }
        None if u.len() == 1 => u[0],
        None => match out.conjunction(&u) {
            Some(m) => m,
            None => return false,
        },
    };
    // the individual can be the context itself, whose conclusions wait in the
    // activation's own list, so the caller applies them before it ends
    let mut sent = a.is_some();
    for (&(r, n), c) in links.iter().zip(&cores) {
        if *c != u && a != Some(n) {
            if !sends.me(Concl::Succ(r, m), out) {
                return false;
            }
            sent = true;
        }
    }
    sent
}

/// R6: the predecessor `m`, by `r1`, and the successor `x` are one.
#[allow(clippy::too_many_arguments)]
fn identify<S: Sink>(
    ix: &Index,
    me: Ex,
    st: &State,
    told: &mut Told,
    m: Ex,
    r1: Role,
    x: Member,
    out: &mut S,
) {
    let roles = &ix.roles;
    match x {
        Member::Link(r2, n2) => {
            if m == me && st.loops.contains(&r1) {
                // the predecessor is the instance itself, so the successor is too
                send_core(ix, me, n2, out);
                out.me(Concl::Loop(r2));
                return;
            }
            // a predecessor holds for good the core it was sent once, and one that is
            // the successor itself holds its own
            if m != n2 && told.first(m, n2) {
                send_core(ix, m, n2, out);
            }
            if let Some(i) = roles.inv(r2) {
                let mut work = 0usize;
                let Some(clashes) = roles.clashes_polled(r1, i, |w| {
                    work += w;
                    !work.is_multiple_of(POLL) || out.go_on()
                }) else {
                    return;
                };
                if clashes {
                    out.send(m, Concl::Sub(BOTTOM));
                    return;
                }
                out.send(m, Concl::Succ(i, me));
            }
        }
        Member::Loop(l) => {
            // the instance is its own successor, so it is the predecessor's instance,
            // which has the loops then, also when the predecessor's context is this one
            if m != me {
                send_core(ix, m, me, out);
            }
            out.send(m, Concl::Loop(l));
            out.send(m, Concl::Loop(r1));
        }
    }
}

/// The context derives `b`, an at-most filler: it tells its neighbours, and its loops
/// count as successors in b.
pub fn fill<S: Sink>(ix: &Index, me: Ex, st: &mut State, b: Ex, out: &mut S) {
    hs(st).fills.push(b);
    for (_, srcs) in &st.back {
        for &e in &srcs.list {
            out.send(e, Concl::SuccIn(me, b));
        }
    }
    for &(_, n) in &hs(st).succ.list {
        out.send(n, Concl::PredIn(me, b));
    }
    if st.loops.is_empty() {
        return;
    }
    let roles = &ix.roles;
    let loops = st.loops.clone();
    let mut i = 0;
    while let Some((s, b2)) = atmost_at(ix, st, i) {
        i += 1;
        if b2 != b {
            continue;
        }
        for &l in &loops {
            if roles.sub(l, s) {
                counted(ix, me, st, s, b, Member::Loop(l), out);
            }
        }
    }
    // the loop now counts the context itself among the neighbours, which R7 reads
    counted_full(ix, me, st, None, out);
}

/// A backward link from `e` by `r`: the source learns the fillers the context holds, and
/// R6 runs for the fillers the source holds, `owl:Thing` and those it told the context
/// of through an earlier link.
pub fn back<S: Sink>(ix: &Index, me: Ex, st: &mut State, e: Ex, r: Role, out: &mut S) {
    if let Some(x) = &st.extra {
        for &b in &x.horn.fills {
            out.send(e, Concl::SuccIn(me, b));
        }
    }
    let roles = &ix.roles;
    let Some(i) = roles.inv(r) else { return };
    if !has_atmost(ix, st) {
        return;
    }
    if st.loops.is_empty()
        && st
            .extra
            .as_ref()
            .is_none_or(|x| x.horn.succ.list.is_empty())
    {
        return;
    }
    sync(ix, st, out);
    let mut told = Told::take(ix, st);
    let mut idx = 0;
    while let Some((s, b)) = atmost_at(ix, st, idx) {
        idx += 1;
        if roles.sub(i, s) && held_pred(st, e, b) {
            for y in members(ix, st, s, b) {
                identify(ix, me, st, &mut told, e, r, y, out);
            }
        }
    }
    told.put(st, out);
}

/// `SuccIn(n, b)`: the successor n holds b.
pub fn succ_in<S: Sink>(ix: &Index, me: Ex, st: &mut State, n: Ex, b: Ex, out: &mut S) -> bool {
    if !hs(st).succ_in.insert((n, b)) {
        return false;
    }
    if has_atmost(ix, st) {
        sync(ix, st, out);
    }
    let roles = &ix.roles;
    let dom = dominates(ix);
    let h: &HornSt = hs(st);
    let found: Vec<(Role, Role)> = top_atmost(ix)
        .iter()
        .chain(&h.atmost)
        .filter(|&&(_, b2)| b2 == b)
        .flat_map(|&(s, _)| {
            h.succ
                .list
                .iter()
                .filter(move |&&(r, n2)| {
                    n2 == n
                        && roles.sub(r, s)
                        && !(dom
                            && h.dom
                                .as_deref()
                                .is_some_and(|d| d.dominated.contains(&(r, n2))))
                })
                .map(move |&(r, _)| (s, r))
        })
        .collect();
    for (s, r) in found {
        counted(ix, me, st, s, b, Member::Link(r, n), out);
    }
    true
}

/// `PredIn(m, b)`: the predecessor m holds b.
pub fn pred_in<S: Sink>(ix: &Index, me: Ex, st: &mut State, m: Ex, b: Ex, out: &mut S) -> bool {
    if !hs(st).pred_in.insert((m, b)) {
        return false;
    }
    if has_atmost(ix, st) {
        sync(ix, st, out);
    }
    let roles = &ix.roles;
    let atmost: Vec<Role> = top_atmost(ix)
        .iter()
        .chain(&hs(st).atmost)
        .filter(|&&(_, b2)| b2 == b)
        .map(|&(s, _)| s)
        .collect();
    let mut told = Told::take(ix, st);
    for s in atmost {
        let k = members(ix, st, s, b);
        for (r1, srcs) in &st.back {
            if srcs.contains(&m) && roles.inv(*r1).is_some_and(|i| roles.sub(i, s)) {
                for &x in &k {
                    identify(ix, me, st, &mut told, m, *r1, x, out);
                }
            }
        }
    }
    told.put(st, out);
    true
}

/// A new loop by `r`: one by r⁻ too, a clash with a disjoint or asymmetric role, and a
/// successor that the at-most restrictions count.
pub fn self_loop<S: Sink>(ix: &Index, me: Ex, st: &mut State, r: Role, out: &mut S) {
    let roles = &ix.roles;
    if let Some(i) = roles.inv(r) {
        out.me(Concl::Loop(i));
    }
    if !roles.clash.is_empty() {
        let mut work = 0usize;
        for &l in &st.loops {
            let Some(clashes) = roles.clashes_polled(l, r, |w| {
                work += w;
                !work.is_multiple_of(POLL) || out.go_on()
            }) else {
                return;
            };
            if clashes {
                out.me(Concl::Sub(BOTTOM));
                return;
            }
        }
    }
    if !has_atmost(ix, st) {
        return;
    }
    let mut i = 0;
    while let Some((s, b)) = atmost_at(ix, st, i) {
        i += 1;
        if roles.sub(r, s) && held_own(st, b) {
            counted(ix, me, st, s, b, Member::Loop(r), out);
        }
    }
}

/// Whether an expression adds nothing that every context does not hold, which
/// [`HornIx::ABSORBED`] describes.
#[inline]
fn absorbed(ix: &Index, a: Ex) -> bool {
    ix.horn.as_ref().is_some_and(|h| h.is(a, HornIx::ABSORBED))
}

// The rules of Tier H with individuals (roadmap item 692, F24 "The Horn rules with
// individuals"). A context is singular when it has at most one instance: when it derives
// an individual, or when an at-most restriction of a singular successor counts it. R7
// identifies two real predecessors that an at-most restriction of a singular context
// counts, and R8 derives `owl:Nothing` from two roles that clash on a pair of elements a
// singular context forces. Contexts that stand for one element exchange their subsumers,
// Horn successors, backward links with what they know of each predecessor, and loops.

/// Whether the context is singular.
fn is_singular(st: &State) -> bool {
    st.extra.as_ref().is_some_and(|x| x.horn.singular)
}

/// Whether two roles clash (symmetric), polling traversed postings and propagating
/// cancellation as `None`.
fn clash_polled(ix: &Index, r1: Role, r2: Role, poll: impl FnMut(usize) -> bool) -> Option<bool> {
    let roles = &ix.roles;
    if roles.clash.is_empty() {
        return Some(false);
    }
    roles.clashes_polled(r1, r2, poll)
}

/// Sends a conclusion to the contexts that stand for the same element as this one: the
/// partners R7 identified, and, when `noms` says so, the individuals the context derives
/// and the contexts that stand for the context's individual.
pub fn spread<S: Sink>(st: &State, c: Concl, noms: bool, members: bool, out: &mut S) {
    let Some(x) = &st.extra else { return };
    let mut work = 0usize;
    let mut poll = |out: &mut S| {
        work += 1;
        !work.is_multiple_of(POLL) || out.go_on()
    };
    for &k in &x.horn.same.list {
        out.send(k, c);
        if !poll(out) {
            return;
        }
    }
    if noms {
        for &n in &x.noms {
            out.send(n, c);
            if !poll(out) {
                return;
            }
        }
    }
    if members {
        for &m in &x.members.list {
            out.send(m, c);
            if !poll(out) {
                return;
            }
        }
    }
}

/// The messages or scanned pairs between two polls of the run's bounds in the rules of
/// individuals, whose one inference can send many messages.
pub(super) const POLL: usize = 32;

/// The poll remainder needs only five bits. Keep the query flag here
/// so ordinary contexts stay the same size.
#[derive(Default, Clone, Copy)]
pub(super) struct R3Progress(u8);

impl R3Progress {
    const SEEDED: u8 = 1 << 7;

    pub(super) fn mark_seeded(&mut self) {
        self.0 |= Self::SEEDED;
    }

    fn seeded(self) -> bool {
        self.0 & Self::SEEDED != 0
    }

    fn reads(self) -> usize {
        usize::from(self.0 & !Self::SEEDED)
    }

    fn carry(&mut self, work: usize) {
        const { assert!(POLL <= R3Progress::SEEDED as usize) };
        self.0 = (self.0 & Self::SEEDED) | (work % POLL) as u8;
    }
}

/// A new subsumer goes to the partners R7 identified; the rules of individuals give it
/// to the context's individuals and the contexts that stand for them.
pub fn spread_sub<S: Sink>(st: &State, d: Ex, out: &mut S) {
    spread(st, Concl::Sub(d), false, false, out);
}

/// What the context knows of its backward links, for a context that stands for the same
/// element: each link, whether its source holds each at-most filler and whether the
/// source is real.
fn send_links<S: Sink>(st: &State, to: Ex, out: &mut S) {
    let mut work = 0usize;
    let mut poll = |out: &mut S| {
        work += 1;
        !work.is_multiple_of(POLL) || out.go_on()
    };
    for (r, srcs) in &st.back {
        for &e in &srcs.list {
            out.send(to, Concl::Back(e, *r));
            if !poll(out) {
                return;
            }
        }
    }
    let Some(x) = &st.extra else { return };
    for &(m, b) in &x.horn.pred_in.list {
        out.send(to, Concl::PredIn(m, b));
        if !poll(out) {
            return;
        }
    }
    for &m in &x.horn.real_preds.list {
        out.send(to, Concl::RealBack(m));
        if !poll(out) {
            return;
        }
    }
}

/// What a real context knows of its own element, for a context that stands for the same
/// element: its loops and its Horn successors. The subsumers go by the rules of
/// individuals.
pub fn send_own<S: Sink>(st: &State, to: Ex, out: &mut S) {
    let mut work = 0usize;
    for &l in &st.loops {
        out.send(to, Concl::Loop(l));
        work += 1;
        if work.is_multiple_of(POLL) && !out.go_on() {
            return;
        }
    }
    if let Some(x) = &st.extra {
        for &(r, n) in &x.horn.succ.list {
            out.send(to, Concl::Succ(r, n));
            work += 1;
            if work.is_multiple_of(POLL) && !out.go_on() {
                return;
            }
        }
    }
}

/// The context derives the individual `n`: it gives `n` its backward links, with what it
/// knows of each predecessor, which hold of `n` whether or not the context has an
/// instance, and, when real, its loops and Horn successors. It is singular.
pub fn derived_nominal<S: Sink>(ix: &Index, me: Ex, st: &mut State, n: Ex, out: &mut S) {
    if n != me {
        send_links(st, n, out);
        if st.real {
            send_own(st, n, out);
        }
    }
    singular(ix, me, st, false, out);
}

/// The context becomes real: its individuals take its loops and Horn successors, and its
/// successors learn that a predecessor is real.
pub fn became_real<S: Sink>(ix: &Index, me: Ex, st: &State, out: &mut S) {
    if let Some(x) = &st.extra {
        for &n in &x.noms {
            send_own(st, n, out);
        }
        for &(r, n) in &x.horn.succ.list {
            if real_back_along(ix, r) {
                out.send(n, Concl::RealBack(me));
            }
        }
    }
}

/// The context is singular: when `counted` an at-most restriction of a singular
/// successor counts it. It tells the predecessors its at-most restrictions count, and R7
/// and R8 run over what it holds.
pub fn singular<S: Sink>(ix: &Index, me: Ex, st: &mut State, counted: bool, out: &mut S) {
    let h = hs(st);
    if counted && !h.counted {
        h.counted = true;
        out.merged();
    }
    if h.singular {
        return;
    }
    h.singular = true;
    out.merged();
    propagate_singular(ix, st, out);
    r7(ix, me, st, None, out);
    let links: Vec<(Role, Small<Ex>)> = st.back.iter().map(|(r, s)| (*r, s.clone())).collect();
    // the scans inside poll when they are long, and the calls poll when they are many
    let mut work = 0usize;
    for (r, srcs) in links {
        for &m in &srcs.list {
            if !r8_back(ix, me, st, m, r, out) {
                return;
            }
            work += 1;
            if work.is_multiple_of(64) && !out.go_on() {
                return;
            }
        }
    }
}

/// A lifted restriction can count a predecessor only on the inverse
/// of a backward link or a superrole of that inverse. With a large
/// table and few links, look up those roles instead of scanning the
/// table for every new link. Fall back before sending anything when
/// the role or restriction fan-out exceeds the fixed scratch space.
fn lifted_predecessor_slots<'a>(
    ix: &Index,
    st: &State,
    slots: &'a mut [usize; 32],
) -> Option<&'a [usize]> {
    let top = top_atmost(ix);
    if top.len() < 64 || st.back.len() > slots.len() {
        return None;
    }
    let mut room = slots.len();
    let mut len = 0;
    for (r, _) in &st.back {
        let Some(inv) = ix.roles.inv(*r) else {
            continue;
        };
        let supers = ix
            .roles
            .sup
            .get(inv as usize)
            .map_or(&[][..], Vec::as_slice);
        room = room.checked_sub(1 + supers.len())?;
        // Roles::sub also admits identity when the closure omits it.
        for p in std::iter::once(inv).chain(supers.iter().copied().filter(|&p| p != inv)) {
            let mut i = top.partition_point(|&(role, _)| role < p);
            while top.get(i).is_some_and(|&(role, _)| role == p) {
                *slots.get_mut(len)? = i;
                len += 1;
                i += 1;
            }
        }
    }
    slots[..len].sort_unstable();
    Some(&slots[..len])
}

/// Tells each predecessor that an at-most restriction of this singular context counts
/// that it is singular.
fn propagate_singular<S: Sink>(ix: &Index, st: &mut State, out: &mut S) {
    if !is_singular(st) || st.back.is_empty() {
        return;
    }
    let mut slots = [0; 32];
    let selected = lifted_predecessor_slots(ix, st, &mut slots);
    let mut i = if selected.is_some() {
        top_atmost(ix).len()
    } else {
        0
    };
    let mut previous = None;
    let mut selected = selected.unwrap_or_default().iter().copied();
    loop {
        let (s, b) = if let Some(slot) = selected.next() {
            if previous == Some(slot) {
                continue;
            }
            previous = Some(slot);
            top_atmost(ix)[slot]
        } else if let Some(pair) = atmost_at(ix, st, i) {
            i += 1;
            pair
        } else {
            break;
        };
        for (m, _) in preds(ix, st, s, b) {
            if hs(st).told_singular.insert(m) {
                out.send(m, Concl::Singular);
            }
        }
    }
}

/// R7 at a singular context: two real predecessors that one at-most restriction counts
/// are one element, and so are a real predecessor and the context itself when a loop
/// counts the context. With `only`, the pairs considered are those with that
/// predecessor.
fn r7<S: Sink>(ix: &Index, me: Ex, st: &mut State, only: Option<Ex>, out: &mut S) {
    if !is_singular(st) {
        return;
    }
    r7_spare(ix, me, st, only, out);
}

/// The steps of reading after which [`r7_spare`] checks the run's bounds: one for an
/// at-most restriction, for each group of backward links it looks at, for each source
/// of a group it counts, for each loop and for each predecessor of a pair it visits,
/// and the length of the table of the roles that clash for each lookup in it.
const R7_SCAN: usize = 64;

/// [`r7`] without the work that changes nothing (roadmap item 1025). A predecessor that
/// triggers the rule and is not real, or that a restriction does not count, is in no
/// pair of that restriction, so the search for the pairs is left out for it. The run's
/// bounds are checked after a restriction that made a pair or a send, and once for
/// every [`R7_SCAN`] steps of reading restrictions, groups of backward links, their
/// sources, loops and pairs, so that a context with many of any of them still stops
/// with the run.
fn r7_spare<S: Sink>(ix: &Index, me: Ex, st: &mut State, only: Option<Ex>, out: &mut S) {
    let is_real = |st: &State, m: Ex| {
        st.extra
            .as_ref()
            .is_some_and(|x| x.horn.real_preds.contains(&m))
    };
    if let Some(o) = only
        && !is_real(st, o)
    {
        return;
    }
    let roles = &ix.roles;
    let mut i = 0;
    let mut steps = 0usize;
    // counts steps of reading, and answers whether the run goes on
    let mut read = |n: usize, out: &mut S| {
        steps += n;
        if steps < R7_SCAN {
            return true;
        }
        steps = 0;
        out.go_on()
    };
    while let Some((s, b)) = atmost_at(ix, st, i) {
        i += 1;
        if !read(1, out) {
            return;
        }
        // whether the restriction counts the predecessor that triggers the rule, by a
        // backward link from it by a role under S⁻ and B among what it holds, and then
        // the real predecessors it counts in the order of [`preds`]
        if let Some(o) = only {
            let mut counts = false;
            if held_pred(st, o, b) {
                for (r, srcs) in &st.back {
                    if !read(1, out) {
                        return;
                    }
                    if roles.inv(*r).is_some_and(|i| roles.sub(i, s)) && srcs.contains(&o) {
                        counts = true;
                        break;
                    }
                }
            }
            if !counts {
                continue;
            }
        }
        let mut real: Vec<(Ex, Role)> = Vec::new();
        for (r, srcs) in &st.back {
            if !read(1, out) {
                return;
            }
            if roles.inv(*r).is_some_and(|i| roles.sub(i, s)) {
                // the links that carry realness are those of the roles a restriction of
                // the index counts, the context's own among them
                debug_assert!(
                    ix.horn.as_ref().is_none_or(|h| h.counts_back(*r)),
                    "an at-most restriction counts a link whose role carries no realness"
                );
                for &m in &srcs.list {
                    if !read(1, out) {
                        return;
                    }
                    if held_pred(st, m, b) && is_real(st, m) {
                        real.push((m, *r));
                    }
                }
            }
        }
        if real.is_empty() {
            continue;
        }
        // whether a loop of the context is a successor that the restriction counts,
        // which [`members`] lists with the links
        let mut looped = false;
        if held_own(st, b) {
            for &l in &st.loops {
                if !read(1, out) {
                    return;
                }
                if roles.sub(l, s) {
                    looped = true;
                    break;
                }
            }
        }
        for &(m1, r1) in &real {
            if !read(1, out) {
                return;
            }
            if only.is_some_and(|o| m1 != o) {
                continue;
            }
            if looped {
                out.send(m1, Concl::Same(me));
                out.me(Concl::Same(m1));
            }
            for &(m2, r2) in &real {
                if !read(1, out) {
                    return;
                }
                if m2 == m1 || (only.is_none() && m2 > m1) {
                    continue;
                }
                let Some(is_clash) = clash_polled(ix, r1, r2, |w| read(w, out)) else {
                    return;
                };
                if is_clash {
                    out.send(m1, Concl::Sub(BOTTOM));
                    out.send(m2, Concl::Sub(BOTTOM));
                } else {
                    out.send(m1, Concl::Same(m2));
                    out.send(m2, Concl::Same(m1));
                }
            }
        }
        // a restriction with one real predecessor and no loop made no pair and no send
        if (looped || real.len() > 1) && !out.go_on() {
            return;
        }
    }
}

/// R8 at a singular context, for a backward link from `m` by `r`: two links from `m` by
/// roles that clash make `m` unsatisfiable, and a forward link to `m` by a role that
/// clashes with `r⁻` makes the context unsatisfiable.
fn r8_back<S: Sink>(ix: &Index, _me: Ex, st: &mut State, m: Ex, r: Role, out: &mut S) -> bool {
    if !is_singular(st) || ix.roles.clash.is_empty() {
        return true;
    }
    // the scans poll the run's bounds, and the answer is whether the run goes on
    let mut work = 0usize;
    for (r2, srcs) in &st.back {
        if *r2 != r && srcs.contains(&m) {
            let Some(is_clash) = clash_polled(ix, r, *r2, |w| {
                work += w;
                !work.is_multiple_of(64) || out.go_on()
            }) else {
                return false;
            };
            if is_clash {
                out.send(m, Concl::Sub(BOTTOM));
            }
        }
        work += 1;
        if work.is_multiple_of(64) && !out.go_on() {
            return false;
        }
    }
    if let Some(i) = ix.roles.inv(r)
        && let Some(x) = &st.extra
    {
        for &(r1, n) in &x.horn.succ.list {
            if n == m {
                let Some(is_clash) = clash_polled(ix, r1, i, |w| {
                    work += w;
                    !work.is_multiple_of(64) || out.go_on()
                }) else {
                    return false;
                };
                if is_clash {
                    out.me(Concl::Sub(BOTTOM));
                    break;
                }
            }
            work += 1;
            if work.is_multiple_of(64) && !out.go_on() {
                return false;
            }
        }
    }
    true
}

/// R8 at a singular context, for a forward link to `n` by `r1`: a backward link from `n`
/// by a role whose inverse clashes with `r1` makes the context unsatisfiable.
fn r8_succ<S: Sink>(ix: &Index, st: &State, r1: Role, n: Ex, out: &mut S) {
    if !is_singular(st) || ix.roles.clash.is_empty() {
        return;
    }
    let mut work = 0usize;
    for (r2, srcs) in &st.back {
        if srcs.contains(&n)
            && let Some(i) = ix.roles.inv(*r2)
        {
            let Some(is_clash) = clash_polled(ix, r1, i, |w| {
                work += w;
                !work.is_multiple_of(64) || out.go_on()
            }) else {
                return;
            };
            if is_clash {
                out.me(Concl::Sub(BOTTOM));
                return;
            }
        }
        work += 1;
        if work.is_multiple_of(64) && !out.go_on() {
            return;
        }
    }
}

/// `RealBack(m)`: the predecessor m is real.
pub fn real_back<S: Sink>(ix: &Index, me: Ex, st: &mut State, m: Ex, out: &mut S) -> bool {
    if !hs(st).real_preds.insert(m) {
        return false;
    }
    spread(st, Concl::RealBack(m), true, false, out);
    r7(ix, me, st, Some(m), out);
    true
}

/// `Same(k)`: the context k stands for the same element, and takes everything this
/// context holds now; what comes later goes to it as it comes.
pub fn same<S: Sink>(_ix: &Index, me: Ex, st: &mut State, k: Ex, out: &mut S) -> bool {
    if k == me || !hs(st).same.insert(k) {
        return false;
    }
    if st.bottom {
        out.send(k, Concl::Sub(BOTTOM));
        return true;
    }
    for (i, &s) in st.subs.iter().enumerate() {
        out.send(k, Concl::Sub(s));
        if (i + 1).is_multiple_of(POLL) && !out.go_on() {
            return true;
        }
    }
    send_own(st, k, out);
    send_links(st, k, out);
    true
}

/// A new backward link from `e` by `r` in a run with individuals: it goes to the
/// contexts that stand for the same element and to the individuals the context derives,
/// the singular context tells `e` when the link counts, and R7 and R8 run for it.
pub fn back_full<S: Sink>(ix: &Index, me: Ex, st: &mut State, e: Ex, r: Role, out: &mut S) {
    spread(st, Concl::Back(e, r), true, false, out);
    if is_singular(st) {
        propagate_singular(ix, st, out);
        r7(ix, me, st, Some(e), out);
        let _ = r8_back(ix, me, st, e, r, out);
    }
}

/// A new loop by `r` in a run with individuals goes to the contexts that stand for the
/// same element, and R7 runs for the loop, which counts the context itself.
pub fn loop_full<S: Sink>(ix: &Index, me: Ex, st: &mut State, r: Role, out: &mut S) {
    spread(st, Concl::Loop(r), st.real, true, out);
    r7(ix, me, st, None, out);
}

/// A new Horn successor by `r` in `n` in a run with individuals goes to the contexts that
/// stand for the same element, and R8 runs for it.
pub fn succ_full<S: Sink>(ix: &Index, _me: Ex, st: &mut State, r: Role, n: Ex, out: &mut S) {
    spread(st, Concl::Succ(r, n), st.real, true, out);
    r8_succ(ix, st, r, n, out);
}

/// A new at-most restriction or a new predecessor filler at a singular context in a run
/// with individuals: the predecessors it counts learn that they are singular, and R7 runs.
pub fn counted_full<S: Sink>(ix: &Index, me: Ex, st: &mut State, only: Option<Ex>, out: &mut S) {
    if is_singular(st) {
        propagate_singular(ix, st, out);
        r7(ix, me, st, only, out);
    }
}

#[cfg(test)]
mod tests {
    use super::super::horn::HornIx;
    use super::super::index::{Axioms, Interner, Node};
    use super::*;
    use crate::model::Class;

    /// A sink that counts charges and releases and lets the run go on for a number of
    /// checks.
    struct Checks {
        reserved: usize,
        released: usize,
        left: std::cell::Cell<usize>,
    }

    impl Checks {
        fn new(left: usize) -> Checks {
            Checks {
                reserved: 0,
                released: 0,
                left: std::cell::Cell::new(left),
            }
        }
    }

    impl Sink for Checks {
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
            let left = self.left.get();
            self.left.set(left.saturating_sub(1));
            left > 0
        }
        fn core(&self, ix: &Index, e: Ex, out: &mut Vec<Ex>) {
            out.clear();
            super::super::saturate::flatten(ix, e, out);
        }
    }

    /// An index of `n` classes whose Horn rules pass over dominated successors.
    fn index(n: usize) -> (Index, Vec<Ex>) {
        let mut it = Interner::new();
        let cs: Vec<Ex> = (0..n)
            .map(|k| it.class(&Class::new(format!("urn:dominate:c{k}"))))
            .collect();
        let _ = it.node(Node::Top);
        let mut ix = Index::build(&Axioms::default(), &mut it, None, &|| false).unwrap();
        ix.horn = Some(Box::new(HornIx {
            flags: Vec::new(),
            base: it.nodes.len() as Ex,
            dominate: true,
            recursive_existentials: false,
            share_successors: false,
            dead: Vec::new(),
            uncounted: Vec::new(),
            top_atmost: Vec::new(),
            body_exist: Vec::new(),
            blocks: Default::default(),
            defer: None,
        }));
        (ix, cs)
    }

    /// A sink that records what a flush sends and counts its checks of the sent
    /// messages, and answers that the run stopped after a number of them. It keeps the
    /// default answer of [`Sink::stopped`], so that the flush stops on the check's answer.
    struct Recorded {
        sent: Vec<(Ex, Concl)>,
        local: Vec<Concl>,
        checks: usize,
        left: usize,
    }

    impl Sink for Recorded {
        fn send(&mut self, to: Ex, c: Concl) {
            self.sent.push((to, c));
        }
        fn me(&mut self, c: Concl) {
            self.local.push(c);
        }
        fn sent_go_on(&mut self) -> bool {
            self.checks += 1;
            self.left = self.left.saturating_sub(1);
            self.left > 0
        }
        fn core(&self, ix: &Index, e: Ex, out: &mut Vec<Ex>) {
            out.clear();
            super::super::saturate::flatten(ix, e, out);
        }
    }

    /// An index of two classes, an individual and three roles, of which role 0 is under role 1 and
    /// roles 0 and 2 are inverses, for the rules that read a link's role.
    fn roles_index() -> (Index, Ex, Ex) {
        let mut it = Interner::new();
        let me = it.class(&Class::new("urn:spare:me"));
        let n = it.class(&Class::new("urn:spare:n"));
        // the rules pass over a covered link only in a run with individuals
        let _ = it.nominal(&crate::model::NamedIndividual::new("urn:spare:a"));
        let _ = it.node(Node::Top);
        let mut ix = Index::build(&Axioms::default(), &mut it, None, &|| false).unwrap();
        ix.roles.sup = vec![vec![0, 1], vec![1], vec![2]];
        ix.roles.inv = vec![2, super::super::index::NO_ROLE, 0];
        ix.horn = Some(Box::new(HornIx {
            flags: Vec::new(),
            base: it.nodes.len() as Ex,
            dominate: false,
            recursive_existentials: false,
            share_successors: false,
            dead: Vec::new(),
            uncounted: Vec::new(),
            top_atmost: Vec::new(),
            body_exist: Vec::new(),
            blocks: Default::default(),
            defer: None,
        }));
        (ix, me, n)
    }

    /// A sink that records the messages and counts the checks of the run's bounds.
    struct Polled {
        sent: Vec<(Ex, Concl)>,
        local: Vec<Concl>,
        checks: std::cell::Cell<usize>,
    }

    impl Polled {
        fn new() -> Polled {
            Polled {
                sent: Vec::new(),
                local: Vec::new(),
                checks: std::cell::Cell::new(0),
            }
        }
    }

    impl Sink for Polled {
        fn send(&mut self, to: Ex, c: Concl) {
            self.sent.push((to, c));
        }
        fn me(&mut self, c: Concl) {
            self.local.push(c);
        }
        fn go_on(&self) -> bool {
            self.checks.set(self.checks.get() + 1);
            true
        }
        fn core(&self, ix: &Index, e: Ex, out: &mut Vec<Ex>) {
            out.clear();
            super::super::saturate::flatten(ix, e, out);
        }
    }

    /// A link that the Horn rules give a context beside a link to the same context by a
    /// subrole is passed over and sends nothing, while the link by the subrole that
    /// comes second is kept, as is a link by another role (item 1025).
    #[test]
    fn a_link_beside_one_by_a_subrole_is_passed_over() {
        let (ix, me, n) = roles_index();
        let mut st = State::default();
        let mut out = Polled::new();
        assert!(succ(&ix, me, &mut st, 0, n, false, &mut out));
        assert_eq!(out.sent, vec![(n, Concl::Back(me, 0))]);
        let mut out = Polled::new();
        assert!(!succ(&ix, me, &mut st, 1, n, false, &mut out));
        assert!(out.sent.is_empty() && out.local.is_empty());
        assert_eq!(hs(&mut st).succ.list, vec![(0, n)]);
        // a link by a role with an inverse stays beside a subrole's link whose inverse
        // the run does not have, since the target reads its links through the inverse
        let mut other =
            Index::build(&Axioms::default(), &mut Interner::new(), None, &|| false).unwrap();
        other.nominals = ix.nominals.clone();
        other.roles.sup = vec![vec![0, 1], vec![1], vec![2]];
        other.roles.inv = vec![super::super::index::NO_ROLE, 2, 1];
        other.horn = Some(Box::new(HornIx {
            flags: Vec::new(),
            base: ix.horn.as_ref().unwrap().base,
            dominate: false,
            recursive_existentials: false,
            share_successors: false,
            dead: Vec::new(),
            uncounted: Vec::new(),
            top_atmost: Vec::new(),
            body_exist: Vec::new(),
            blocks: Default::default(),
            defer: None,
        }));
        let mut st2 = State::default();
        let mut out = Polled::new();
        assert!(succ(&other, me, &mut st2, 0, n, false, &mut out));
        assert!(succ(&other, me, &mut st2, 1, n, false, &mut out));
        assert_eq!(hs(&mut st2).succ.list, vec![(0, n), (1, n)]);
        // with both inverses in the run, as every named role has, the link by role 1 is
        // passed over when the inverse of role 0 is under its inverse, and kept when not
        for under in [true, false] {
            let mut both =
                Index::build(&Axioms::default(), &mut Interner::new(), None, &|| false).unwrap();
            both.nominals = ix.nominals.clone();
            both.roles.sup = vec![
                vec![0, 1],
                vec![1],
                if under { vec![2, 3] } else { vec![2] },
                vec![3],
            ];
            both.roles.inv = vec![2, 3, 0, 1];
            both.horn = Some(Box::new(HornIx {
                flags: Vec::new(),
                base: ix.horn.as_ref().unwrap().base,
                dominate: false,
                recursive_existentials: false,
                share_successors: false,
                dead: Vec::new(),
                uncounted: Vec::new(),
                top_atmost: Vec::new(),
                body_exist: Vec::new(),
                blocks: Default::default(),
                defer: None,
            }));
            let over = under;
            let mut st3 = State::default();
            let mut out = Polled::new();
            assert!(succ(&both, me, &mut st3, 0, n, false, &mut out));
            assert_eq!(succ(&both, me, &mut st3, 1, n, false, &mut out), !over);
            let kept = if over {
                vec![(0, n)]
            } else {
                vec![(0, n), (1, n)]
            };
            assert_eq!(hs(&mut st3).succ.list, kept);
            let backs = if over {
                vec![(n, Concl::Back(me, 0))]
            } else {
                vec![(n, Concl::Back(me, 0)), (n, Concl::Back(me, 1))]
            };
            assert_eq!(out.sent, backs);
        }
        // a link by a role that is not above the first is another link
        let mut out = Polled::new();
        assert!(succ(&ix, me, &mut st, 2, n, false, &mut out));
        assert_eq!(out.sent, vec![(n, Concl::Back(me, 2))]);
        // the link by the superrole that came first stays beside the subrole's
        let mut st = State::default();
        let mut out = Polled::new();
        assert!(succ(&ix, me, &mut st, 1, n, false, &mut out));
        assert!(succ(&ix, me, &mut st, 0, n, false, &mut out));
        assert_eq!(hs(&mut st).succ.list, vec![(1, n), (0, n)]);
    }

    #[test]
    fn singular_filters_lifted_roles_but_keeps_qualifiers_and_local_counts() {
        let (mut ix, me, n) = roles_index();
        ix.roles.sup[0] = vec![1];
        let mut st = State::default();
        hs(&mut st).singular = true;
        st.back.push((2, Small::default()));
        st.back[0].1.insert(me);
        st.back[0].1.insert(n);
        st.back.push((0, Small::default()));
        st.back[1].1.insert(TOP);
        let mut top: Vec<_> = (3..80).map(|r| (r, TOP)).collect();
        top.extend([(0, me), (1, n)]);
        top.sort_unstable();
        ix.horn.as_mut().unwrap().top_atmost = top;
        assert_eq!(
            lifted_predecessor_slots(&ix, &st, &mut [0; 32]),
            Some(&[0usize, 1][..])
        );
        hs(&mut st).pred_in.insert((n, n));
        hs(&mut st).atmost.push((2, TOP));
        let mut out = Polled::new();
        propagate_singular(&ix, &mut st, &mut out);
        assert_eq!(out.sent, [(n, Concl::Singular), (TOP, Concl::Singular)]);
        hs(&mut st).pred_in.insert((me, me));
        propagate_singular(&ix, &mut st, &mut out);
        assert_eq!(&out.sent[2..], [(me, Concl::Singular)]);
        ix.roles.sup[0] = (0..40).collect();
        assert!(lifted_predecessor_slots(&ix, &st, &mut [0; 32]).is_none());
        ix.roles.sup[0].clear();
        ix.horn.as_mut().unwrap().top_atmost = (0..64).map(|b| (0, b)).collect();
        assert!(lifted_predecessor_slots(&ix, &st, &mut [0; 32]).is_none());
    }

    /// R7 at a singular context searches for no pair and checks no bound for a
    /// predecessor that is not real or that no restriction counts, and identifies two
    /// real predecessors that a restriction counts (item 1025).
    #[test]
    fn r7_does_nothing_for_a_predecessor_outside_every_pair() {
        let (ix, me, n) = roles_index();
        let m = TOP;
        let mut st = State::default();
        // the restriction on role 0 counts the sources of links by its inverse, role 2
        hs(&mut st).atmost.push((0, TOP));
        hs(&mut st).singular = true;
        st.back.push((2, Small::default()));
        st.back[0].1.insert(n);
        st.back[0].1.insert(m);
        st.back.push((1, Small::default()));
        st.back[1].1.insert(me);
        // no predecessor is real
        let mut out = Polled::new();
        r7(&ix, me, &mut st, Some(n), &mut out);
        assert!(out.sent.is_empty() && out.local.is_empty());
        assert_eq!(out.checks.get(), 0);
        // one real predecessor makes no pair
        hs(&mut st).real_preds.insert(n);
        let mut out = Polled::new();
        r7(&ix, me, &mut st, Some(n), &mut out);
        assert!(out.sent.is_empty());
        assert_eq!(out.checks.get(), 0);
        // a real predecessor that the restriction does not count is in no pair
        hs(&mut st).real_preds.insert(me);
        let mut out = Polled::new();
        r7(&ix, me, &mut st, Some(me), &mut out);
        assert!(out.sent.is_empty());
        assert_eq!(out.checks.get(), 0);
        // two real predecessors that it counts are one element
        hs(&mut st).real_preds.insert(m);
        let mut out = Polled::new();
        r7(&ix, me, &mut st, Some(m), &mut out);
        assert_eq!(out.sent, vec![(m, Concl::Same(n)), (n, Concl::Same(m))]);
        let mut out = Polled::new();
        r7(&ix, me, &mut st, None, &mut out);
        assert_eq!(out.sent.len(), 2);
    }

    /// A sink that counts the checks of the run's bounds and stops the run at the check
    /// after the first `allow`.
    struct Stopped {
        sent: usize,
        checks: std::cell::Cell<usize>,
        allow: usize,
    }

    impl Sink for Stopped {
        fn send(&mut self, _: Ex, _: Concl) {
            self.sent += 1;
        }
        fn me(&mut self, _: Concl) {
            self.sent += 1;
        }
        fn go_on(&self) -> bool {
            self.checks.set(self.checks.get() + 1);
            self.checks.get() <= self.allow
        }
        fn core(&self, ix: &Index, e: Ex, out: &mut Vec<Ex>) {
            out.clear();
            super::super::saturate::flatten(ix, e, out);
        }
    }

    /// R7 at a singular context of many at-most restrictions that make no pair still
    /// checks the run's bounds while it reads them and stops with the run, whether the
    /// restrictions count the predecessor that triggers the rule, or none, or every
    /// predecessor is considered (item 1025).
    #[test]
    fn r7_over_many_restrictions_without_a_pair_stops_with_the_run() {
        let (ix, me, n) = roles_index();
        let mut st = State::default();
        hs(&mut st).singular = true;
        // role 0 counts the sources of links by its inverse, role 2, and role 2 counts
        // those of links by role 0, of which there are none
        for k in 0..200 {
            hs(&mut st)
                .atmost
                .push((if k % 2 == 0 { 0 } else { 2 }, TOP));
        }
        st.back.push((2, Small::default()));
        st.back[0].1.insert(n);
        st.back.push((1, Small::default()));
        st.back[1].1.insert(me);
        hs(&mut st).real_preds.insert(n);
        hs(&mut st).real_preds.insert(me);
        // `n` is the one real predecessor that half of the restrictions count, `me` is
        // one that none counts, and without a trigger every restriction is read
        for only in [Some(n), Some(me), None] {
            let mut out = Stopped {
                sent: 0,
                checks: std::cell::Cell::new(0),
                allow: 0,
            };
            r7(&ix, me, &mut st, only, &mut out);
            assert_eq!(out.sent, 0);
            assert_eq!(out.checks.get(), 1, "for {only:?}");
        }
    }

    /// R7 at a singular context checks the run's bounds while it reads one restriction's
    /// groups of backward links and their sources, and stops at the first check that
    /// ends the run: a group of many sources of which one or none is real, and many
    /// groups that the restriction does not count (item 1025).
    #[test]
    fn r7_over_many_backward_links_without_a_pair_stops_with_the_run() {
        let (ix, me, _) = roles_index();
        let srcs: Vec<Ex> = (100..600).collect();
        // one group by role 2, the inverse of the restriction's role, with 500 sources
        let mut wide = State::default();
        hs(&mut wide).singular = true;
        hs(&mut wide).atmost.push((0, TOP));
        wide.back.push((2, Small::default()));
        for &m in &srcs {
            wide.back[0].1.insert(m);
        }
        let mut one = wide.clone();
        hs(&mut one).real_preds.insert(srcs[0]);
        // 500 groups by role 1, whose sources the restriction does not count
        let mut many = State::default();
        hs(&mut many).singular = true;
        hs(&mut many).atmost.push((0, TOP));
        for &m in &srcs {
            many.back.push((1, Small::default()));
            many.back.last_mut().unwrap().1.insert(m);
        }
        hs(&mut many).real_preds.insert(me);
        let cases = [
            (one, Some(srcs[0])),
            (wide, None),
            (many.clone(), Some(me)),
            (many, None),
        ];
        for (mut st, only) in cases {
            let st = &mut st;
            let mut out = Stopped {
                sent: 0,
                checks: std::cell::Cell::new(0),
                allow: 0,
            };
            r7(&ix, me, st, only, &mut out);
            assert_eq!((out.sent, out.checks.get()), (0, 1), "for {only:?}");
            // the rules as they were check once after the restriction
            let mut out = Polled::new();
            r7(&ix, me, st, only, &mut out);
            assert!(out.sent.is_empty());
            let least = srcs.len() / 64;
            assert!(out.checks.get() >= least, "for {only:?}");
        }
    }

    /// R7 at a singular context checks the run's bounds while it reads the context's
    /// loops, the predecessors of a pair and the table of the roles that clash, and a
    /// check that ends the run after one that let it go on stops the rule before the
    /// pair it was about to make (item 1025).
    #[test]
    fn r7_stops_with_the_run_before_a_pair_it_has_not_reached() {
        let (mut ix, me, n) = roles_index();
        let m = TOP;
        let stopped = |allow| Stopped {
            sent: 0,
            checks: std::cell::Cell::new(0),
            allow,
        };
        // two real predecessors that the restriction counts, behind 500 that are not real
        let mut st = State::default();
        hs(&mut st).singular = true;
        hs(&mut st).atmost.push((0, TOP));
        st.back.push((2, Small::default()));
        for k in 100..600 {
            st.back[0].1.insert(k);
        }
        st.back[0].1.insert(n);
        st.back[0].1.insert(m);
        hs(&mut st).real_preds.insert(n);
        hs(&mut st).real_preds.insert(m);
        let mut out = Polled::new();
        r7(&ix, me, &mut st, None, &mut out);
        assert_eq!(out.sent.len(), 2);
        let all = out.checks.get();
        // the run ends at the second check, which falls among the predecessors that are
        // not real; the rules as they were check first after the pair
        let mut out = stopped(1);
        r7(&ix, me, &mut st, None, &mut out);
        assert!(all >= 500 / 64);
        assert_eq!((out.sent, out.checks.get()), (0, 2));
        // 200 real predecessors that the restriction counts, of which the first triggers
        // the rule: after its pairs the rule passes the other 199 as first members, and
        // the eighth check, which ends the run, falls among them
        let mut st = State::default();
        hs(&mut st).singular = true;
        hs(&mut st).atmost.push((0, TOP));
        st.back.push((2, Small::default()));
        for k in 100..300 {
            st.back[0].1.insert(k);
            hs(&mut st).real_preds.insert(k);
        }
        let mut out = stopped(7);
        r7(&ix, me, &mut st, Some(100), &mut out);
        assert_eq!(out.sent, 2 * 199);
        assert_eq!(out.checks.get(), 8);
        // loops by roles that the restriction does not count, and one real predecessor
        let mut st = State::default();
        hs(&mut st).singular = true;
        hs(&mut st).atmost.push((0, TOP));
        st.back.push((2, Small::default()));
        st.back[0].1.insert(n);
        hs(&mut st).real_preds.insert(n);
        st.loops = vec![2; 500];
        let mut out = stopped(0);
        r7(&ix, me, &mut st, Some(n), &mut out);
        assert_eq!((out.sent, out.checks.get()), (0, 1));
        // Long-miss polling: two distinct roles whose disjointness postings are long (500
        // non-overlapping groups each) poll traversed postings and stop before emitting `Same`.
        let mut sup = ix.roles.sup.clone();
        let extra_roles = 1010usize;
        if sup.len() < extra_roles {
            for r in sup.len()..extra_roles {
                sup.push(vec![r as Role]);
            }
        }
        // Make role 3 also invert to role 0 so both role 2 and role 3 are counted by `atmost (0, TOP)`.
        sup[3] = vec![3];
        let mut inv = ix.roles.inv.clone();
        if inv.len() < extra_roles {
            inv.resize(extra_roles, crate::classify::index::NO_ROLE);
        }
        inv[3] = 0;
        let mut groups = Vec::with_capacity(1000);
        for k in 0..500 as Role {
            groups.push(crate::classify::index::role_disjoint_pair(2, 10 + k));
            groups.push(crate::classify::index::role_disjoint_pair(3, 510 + k));
        }
        ix.roles.sup = sup;
        ix.roles.inv = inv;
        ix.roles.clash = crate::classify::index::RoleDisjointIndex::build(
            &groups,
            &ix.roles.sup,
            &ix.roles.inv,
            &mut |_, _| Ok::<(), ()>(()),
            &mut |_| Ok::<(), ()>(()),
            &mut || (),
            &mut |_| Ok::<(), ()>(()),
            false,
        )
        .unwrap();
        let mut st = State::default();
        hs(&mut st).singular = true;
        hs(&mut st).atmost.push((0, TOP));
        st.back.push((2, Small::default()));
        st.back[0].1.insert(n);
        st.back.push((3, Small::default()));
        st.back[1].1.insert(m);
        hs(&mut st).real_preds.insert(n);
        hs(&mut st).real_preds.insert(m);
        let mut out = stopped(0);
        r7(&ix, me, &mut st, None, &mut out);
        assert_eq!((out.sent, out.checks.get()), (0, 1));
        let mut out = Polled::new();
        r7(&ix, me, &mut st, None, &mut out);
        assert_eq!(out.sent.len(), 2);
    }

    /// `merge_all` polls `out.go_on()` across miss-heavy successor pairs even when none of the
    /// successors' roles participate in `roles.clash` (signature 0) or share equal roles.
    #[test]
    fn merge_all_miss_heavy_clash_scan_polls_unprojected_and_equal_roles() {
        use crate::classify::index::RoleName;
        use crate::model::ObjectProperty;

        let mut it = Interner::new();
        let s = it.role(RoleName::Object(ObjectProperty::new("urn:miss:s")));
        let u1 = it.role(RoleName::Object(ObjectProperty::new("urn:miss:u1")));
        let u2 = it.role(RoleName::Object(ObjectProperty::new("urn:miss:u2")));
        let d1 = it.role(RoleName::Object(ObjectProperty::new("urn:miss:d1")));
        let d2 = it.role(RoleName::Object(ObjectProperty::new("urn:miss:d2")));
        let mut ax = Axioms::default();
        ax.role_subs.push((u1, s));
        ax.role_subs.push((u2, s));
        let mut ix = Index::build(&ax, &mut it, None, &|| false).unwrap();
        // Put an unrelated disjoint pair `(d1, d2)` in `roles.clash` so `u1` and `u2` both have
        // signature 0 (no disjointness projection).
        ix.roles.clash = crate::classify::index::RoleDisjointIndex::build(
            &[crate::classify::index::role_disjoint_pair(d1, d2)],
            &ix.roles.sup,
            &ix.roles.inv,
            &mut |_, _| Ok::<(), ()>(()),
            &mut |_| Ok::<(), ()>(()),
            &mut || (),
            &mut |_| Ok::<(), ()>(()),
            false,
        )
        .unwrap();
        let mut st = State::default();
        // Enough distinct successors under `u1` and `u2` so `n * (n - 1) / 2 > POLL`.
        let count = 40usize;
        let mut succs = Vec::with_capacity(count);
        for k in 0..count {
            let n = it.class(&Class::new(format!("urn:miss:m{k}")));
            succs.push((if k % 2 == 0 { u1 } else { u2 }, n));
        }
        let hst = hs(&mut st);
        for &(r, n) in &succs {
            hst.succ.list.push((r, n));
        }
        let mut out = Stopped {
            sent: 0,
            checks: std::cell::Cell::new(0),
            allow: 0,
        };
        let mut flush = FlushSends::new(TOP, &mut out);
        let sent = merge_all(&ix, &mut st, s, TOP, &mut flush.sends, flush.out);
        drop(flush);
        assert!(!sent, "stopped miss-heavy clash scan must abort cleanly");
        assert!(
            out.checks.get() >= 1,
            "merge_all must poll out.go_on() on miss-heavy unprojected/equal role pairs"
        );
    }

    #[test]
    fn deferred_tags_poll_within_one_state_and_release_scratch() {
        let mut out = Checks::new(0);
        {
            let mut scratch = Scratch::new(&mut out);
            let mut tagged = Vec::new();
            let mut work = 1;
            let tags = [0; POLL];
            assert!(collect_tags(&tags, 0, 0, &mut tagged, &mut work, &mut scratch).is_err());
            assert_eq!(tagged.len(), POLL - 2);
        }
        assert_eq!(out.reserved, out.released);
    }

    #[test]
    fn deferred_tags_poll_singletons_long_runs_and_conflicting_fillers() {
        let n = POLL * 2;
        for (unique, conflict, allow) in [(true, false, 0), (false, false, 0), (false, true, 2)] {
            let tags: Vec<_> = (0..n)
                .map(|i| {
                    (
                        if unique { i as u32 } else { 0 },
                        u32::from(conflict && i > 0),
                        i,
                    )
                })
                .collect();
            let mut kept = vec![false; n];
            let mut work = 0;
            let out = Checks::new(allow);
            assert_eq!(keep_conflicts(&tags, &mut kept, &mut work, &out), Err(()));
            assert_eq!(work, (allow + 1) * POLL);
            assert!(kept.iter().filter(|&&keep| keep).count() < POLL);
            kept.fill(false);
            let kept_count = keep_conflicts(&tags, &mut kept, &mut 0, &Checks::new(4)).unwrap();
            assert_eq!(kept_count, if conflict { n } else { 0 });
            assert!(kept.iter().all(|&flag| flag == conflict));
        }
    }

    #[test]
    fn named_sends_poll_local_and_remote_cores() {
        let core: Vec<Ex> = (10..10 + (POLL * 3) as Ex).collect();
        for a in [TOP, BOTTOM] {
            let mut out = Stopped {
                sent: 0,
                checks: std::cell::Cell::new(0),
                allow: 1,
            };
            let mut flush = FlushSends::new(TOP, &mut out);
            send_named(a, &core, &mut flush.sends, flush.out);
            assert!(flush.sends.stop);
            drop(flush);
            assert_eq!(out.checks.get(), 2);
            assert_eq!(out.sent, POLL * 2 - 1);
        }
    }

    #[test]
    fn local_sends_preadmit_rehash_and_release_on_refusal_and_success() {
        use super::super::dl_clause::{hash_table_bytes, next_hash_table_bytes};

        #[derive(Default)]
        struct Limited {
            limit: usize,
            held: usize,
            refused: bool,
            sent: usize,
        }
        impl Sink for Limited {
            fn send(&mut self, _: Ex, _: Concl) {
                unreachable!()
            }
            fn me(&mut self, _: Concl) {
                self.sent += 1;
            }
            fn admit_data(&mut self, bytes: usize) -> bool {
                if self.held + bytes > self.limit {
                    self.refused = true;
                    return false;
                }
                self.held += bytes;
                true
            }
            fn release_data(&mut self, bytes: usize) {
                self.held -= bytes;
            }
        }
        let entry = size_of::<Concl>();
        let mut denied = Limited::default();
        {
            let mut flush = FlushSends::new(TOP, &mut denied);
            send_named(TOP, &[10, 11], &mut flush.sends, flush.out);
            assert!(flush.sends.stop);
            assert_eq!(flush.sends.own.capacity(), 0);
        }
        assert!(denied.refused);
        assert_eq!((denied.sent, denied.held), (0, 0));

        for refuse in [true, false] {
            let mut out = Limited {
                limit: next_hash_table_bytes(0, entry).unwrap(),
                ..Default::default()
            };
            {
                let mut flush = FlushSends::new(TOP, &mut out);
                let sends = &mut flush.sends;
                let out = &mut *flush.out;
                sends.me(Concl::Sub(10), out);
                let cap = sends.own.capacity();
                assert_eq!(out.held, hash_table_bytes(cap, entry));
                for i in 1..cap {
                    sends.me(Concl::Sub(10 + i as Ex), out);
                }
                // A duplicate at capacity must not attempt a growth reservation.
                sends.me(Concl::Sub(10), out);
                assert!(!out.refused);
                assert_eq!(out.sent, cap);
                out.limit =
                    out.held + next_hash_table_bytes(cap, entry).unwrap() - usize::from(refuse);
                sends.me(Concl::Sub(10 + cap as Ex), out);
                assert_eq!(sends.stop, refuse);
                assert_eq!(out.refused, refuse);
                assert_eq!(out.sent, cap + usize::from(!refuse));
                assert_eq!(sends.own.capacity() == cap, refuse);
                assert_eq!(out.held, hash_table_bytes(sends.own.capacity(), entry));
            }
            assert_eq!(out.held, 0);
        }
    }

    /// R3 at a real context sends each individual among its successors the fillers of
    /// its universals, counts the messages of each against the run's bounds, and stops
    /// with the run (item 869).
    #[test]
    fn a_flush_at_a_real_context_counts_what_it_sends_the_individuals() {
        let mut it = Interner::new();
        let c = it.class(&Class::new("urn:named:c"));
        let ns: Vec<Ex> = (0..3)
            .map(|k| {
                it.nominal(&crate::model::NamedIndividual::new(format!(
                    "urn:named:n{k}"
                )))
            })
            .collect();
        let _ = it.node(Node::Top);
        let mut ix = Index::build(&Axioms::default(), &mut it, None, &|| false).unwrap();
        ix.horn = Some(Box::new(HornIx {
            flags: Vec::new(),
            base: it.nodes.len() as Ex,
            dominate: false,
            recursive_existentials: false,
            share_successors: false,
            dead: Vec::new(),
            uncounted: Vec::new(),
            top_atmost: Vec::new(),
            body_exist: Vec::new(),
            blocks: Default::default(),
            defer: None,
        }));
        let state = |real: bool| {
            let mut st = State {
                real,
                ..State::default()
            };
            let h = hs(&mut st);
            for &n in &ns {
                h.succ.insert((0, n));
            }
            h.alls.push((0, c));
            h.all_roles.push(0);
            h.dirty = true;
            st
        };
        let sink = |left: usize| Recorded {
            sent: Vec::new(),
            local: Vec::new(),
            checks: 0,
            left,
        };
        // every individual takes the filler, with a check after each, and the context,
        // which is the class, gets no successor
        let me = c;
        let mut out = sink(usize::MAX);
        assert!(flush(&ix, me, &mut state(true), &mut out));
        let expected: Vec<(Ex, Concl)> = ns.iter().map(|&n| (n, Concl::Sub(c))).collect();
        assert_eq!(out.sent, expected);
        assert_eq!(out.checks, ns.len());
        assert!(out.local.is_empty());
        // the run stops at the first check, and the flush sends no more
        let mut out = sink(1);
        flush(&ix, me, &mut state(true), &mut out);
        assert_eq!(out.sent, expected[..1]);
    }

    /// R3 at an individual that is its own successor by several roles sends the context
    /// each filler once in a flush. The messages wait in the activation's own list,
    /// which no bound counts, so the list grows by the distinct fillers and not by the
    /// fillers of every role (item 869).
    #[test]
    fn a_flush_at_an_individual_sends_the_context_itself_each_member_once() {
        let mut it = Interner::new();
        let d = it.class(&Class::new("urn:named:d"));
        let cs: Vec<Ex> = (0..3)
            .map(|k| it.class(&Class::new(format!("urn:named:c{k}"))))
            .collect();
        let a = it.nominal(&crate::model::NamedIndividual::new("urn:named:a"));
        let _ = it.node(Node::Top);
        let mut ix = Index::build(&Axioms::default(), &mut it, None, &|| false).unwrap();
        ix.horn = Some(Box::new(HornIx {
            flags: Vec::new(),
            base: it.nodes.len() as Ex,
            dominate: false,
            recursive_existentials: false,
            share_successors: false,
            dead: Vec::new(),
            uncounted: Vec::new(),
            top_atmost: Vec::new(),
            body_exist: Vec::new(),
            blocks: Default::default(),
            defer: None,
        }));
        // a is its own successor by three roles, each with a filler of its own and one
        // that all three share
        let mut st = State {
            real: true,
            ..State::default()
        };
        let h = hs(&mut st);
        for (r, &c) in cs.iter().enumerate() {
            let r = r as Role;
            h.succ.insert((r, a));
            h.alls.push((r, c));
            h.alls.push((r, d));
            h.all_roles.push(r);
        }
        h.dirty = true;
        let mut out = Recorded {
            sent: Vec::new(),
            local: Vec::new(),
            checks: 0,
            left: usize::MAX,
        };
        assert!(flush(&ix, a, &mut st, &mut out));
        // the three conjunctions hold six fillers in all, four of them distinct
        assert_eq!(out.local.len(), 4, "{:?}", out.local);
        for &e in cs.iter().chain([&d]) {
            assert!(out.local.contains(&Concl::Sub(e)));
        }
        // a already names itself by each role, and its own conclusions need no check
        assert!(out.sent.is_empty());
        assert_eq!(out.checks, 0);
    }

    /// R5 at an individual gives the context each conclusion once in a flush, however
    /// many at-most restrictions count the same successors (item 869).
    #[test]
    fn a_flush_of_several_merges_gives_the_context_each_conclusion_once() {
        let mut it = Interner::new();
        let cs: Vec<Ex> = (0..3)
            .map(|k| it.class(&Class::new(format!("urn:named:c{k}"))))
            .collect();
        let bs: Vec<Ex> = (0..4)
            .map(|k| it.class(&Class::new(format!("urn:named:b{k}"))))
            .collect();
        let a = it.nominal(&crate::model::NamedIndividual::new("urn:named:a"));
        let _ = it.node(Node::Top);
        let mut ix = Index::build(&Axioms::default(), &mut it, None, &|| false).unwrap();
        ix.horn = Some(Box::new(HornIx {
            flags: Vec::new(),
            base: it.nodes.len() as Ex,
            dominate: false,
            recursive_existentials: false,
            share_successors: false,
            dead: Vec::new(),
            uncounted: Vec::new(),
            top_atmost: Vec::new(),
            body_exist: Vec::new(),
            blocks: Default::default(),
            defer: None,
        }));
        // a has itself and three classes as successors by one role, and four at-most
        // restrictions on the role, each of which counts all of them
        let mut st = State {
            real: true,
            ..State::default()
        };
        let h = hs(&mut st);
        for &n in cs.iter().chain([&a]) {
            h.succ.insert((0, n));
            for &b in &bs {
                h.succ_in.insert((n, b));
            }
        }
        for &b in &bs {
            h.atmost.push((0, b));
            h.merges.push((0, b));
        }
        let mut out = Recorded {
            sent: Vec::new(),
            local: Vec::new(),
            checks: 0,
            left: usize::MAX,
        };
        assert!(flush(&ix, a, &mut st, &mut out));
        // each merge gives a the three classes and a link to itself for each of them,
        // and the four merges give the same
        let mut expected: Vec<Concl> = cs.iter().map(|&c| Concl::Sub(c)).collect();
        expected.push(Concl::Succ(0, a));
        out.local.sort();
        expected.sort();
        assert_eq!(out.local, expected);
        assert!(out.sent.is_empty());
    }

    /// A flush merges the successors of one at-most restriction and leaves the others
    /// pending, so the activation's own list holds the links of one restriction and not
    /// of all of them (item 1026).
    #[test]
    fn a_flush_gives_the_context_the_links_of_one_merge_at_a_time() {
        const RESTRICTIONS: u32 = 5;
        let mut it = Interner::new();
        let cs: Vec<Ex> = (0..RESTRICTIONS)
            .map(|k| it.class(&Class::new(format!("urn:named:c{k}"))))
            .collect();
        let ns: Vec<Ex> = (0..RESTRICTIONS)
            .map(|k| {
                it.nominal(&crate::model::NamedIndividual::new(format!(
                    "urn:named:n{k}"
                )))
            })
            .collect();
        let me = it.class(&Class::new("urn:named:me"));
        let _ = it.node(Node::Top);
        let mut ix = Index::build(&Axioms::default(), &mut it, None, &|| false).unwrap();
        ix.horn = Some(Box::new(HornIx {
            flags: Vec::new(),
            base: it.nodes.len() as Ex,
            dominate: false,
            recursive_existentials: false,
            share_successors: false,
            dead: Vec::new(),
            uncounted: Vec::new(),
            top_atmost: Vec::new(),
            body_exist: Vec::new(),
            blocks: Default::default(),
            defer: None,
        }));
        // each role has an at-most restriction of its own, with an individual and a class
        // as its successors, so each restriction merges into a target of its own
        let mut st = State {
            real: true,
            ..State::default()
        };
        let h = hs(&mut st);
        for k in 0..RESTRICTIONS {
            h.succ.insert((k, ns[k as usize]));
            h.succ.insert((k, cs[k as usize]));
            h.atmost.push((k, TOP));
            h.merges.push((k, TOP));
        }
        let mut given: Vec<Concl> = Vec::new();
        for k in 0..RESTRICTIONS {
            let mut out = Recorded {
                sent: Vec::new(),
                local: Vec::new(),
                checks: 0,
                left: usize::MAX,
            };
            assert!(flush(&ix, me, &mut st, &mut out));
            // one link to the individual of the restriction, which takes the class
            assert_eq!(out.local.len(), 1, "flush {k}");
            assert_eq!(out.sent.len(), 1, "flush {k}");
            assert_eq!(hs(&mut st).merges.len() as u32, RESTRICTIONS - 1 - k);
            given.extend(out.local);
        }
        let mut expected: Vec<Concl> = (0..RESTRICTIONS)
            .map(|k| Concl::Succ(k, ns[k as usize]))
            .collect();
        given.sort();
        expected.sort();
        assert_eq!(given, expected);
        let mut out = Recorded {
            sent: Vec::new(),
            local: Vec::new(),
            checks: 0,
            left: usize::MAX,
        };
        assert!(!flush(&ix, me, &mut st, &mut out));
    }

    /// R6 records each pair of a predecessor and a successor whose core it sent, and the
    /// record is charged to the run's memory (item 710).
    #[test]
    fn the_record_of_sent_cores_is_charged() {
        let (ix, cs) = index(2);
        let mut st = State::default();
        let mut told = Told::take(&ix, &mut st);
        let mut out = Checks::new(1);
        assert!(told.first(cs[0], cs[1]));
        assert!(!told.first(cs[0], cs[1]));
        told.put(&mut st, &mut out);
        assert_eq!(out.reserved, TOLD_BYTES + std::mem::size_of::<DomSt>());
        assert_eq!(
            st.extra
                .as_ref()
                .unwrap()
                .horn
                .dom
                .as_deref()
                .unwrap()
                .told
                .list
                .len(),
            1
        );
    }

    /// A sort of many successors polls the run's bounds and stops when the run does, and
    /// the successors it left unsorted still count for the at-most restrictions.
    #[test]
    fn a_sort_of_successors_stops_with_the_run() {
        let (ix, cs) = index(300);
        let mut st = State::default();
        for &c in &cs {
            hs(&mut st).succ.insert((0, c));
        }
        // One initial poll and one poll per 32 comparisons across the nested scans.
        let mut out = Checks::new(2);
        sync(&ix, &mut st, &mut out);
        let d = st.extra.as_ref().unwrap().horn.dom.as_deref().unwrap();
        assert!((1..=8).contains(&d.sorted), "the nested scans did not poll");
        assert_eq!(members(&ix, &st, 0, TOP).len(), cs.len());
        let mut out = Checks::new(usize::MAX);
        sync(&ix, &mut st, &mut out);
        assert_eq!(
            st.extra
                .as_ref()
                .unwrap()
                .horn
                .dom
                .as_deref()
                .unwrap()
                .sorted,
            cs.len()
        );
        assert_eq!(members(&ix, &st, 0, TOP).len(), cs.len());
        assert!(out.reserved > 0);
    }

    #[test]
    fn dominance_polls_each_scan_and_the_tail_after_the_cutoff() {
        assert_eq!(POLL, 32);
        let (ix, cs) = index(LIVE_MOST + 65);
        for allow in 0..3 {
            let mut st = State::default();
            for &c in &cs[..33] {
                hs(&mut st).succ.insert((0, c));
            }
            sync(&ix, &mut st, &mut Checks::new(usize::MAX));
            hs(&mut st).succ.insert((0, cs[33]));
            sync(&ix, &mut st, &mut Checks::new(allow));
            let d = hs(&mut st).dom.as_ref().unwrap();
            assert_eq!(d.sorted, 33, "cancelled scan {allow}");
            assert_eq!(d.live.len(), d.signatures.len());
            sync(&ix, &mut st, &mut Checks::new(usize::MAX));
            assert_eq!(hs(&mut st).dom.as_ref().unwrap().sorted, 34);
        }
        let mut st = State::default();
        for &c in &cs[..LIVE_MOST] {
            hs(&mut st).succ.insert((0, c));
        }
        sync(&ix, &mut st, &mut Checks::new(usize::MAX));
        for &c in &cs[LIVE_MOST..] {
            hs(&mut st).succ.insert((0, c));
        }
        sync(&ix, &mut st, &mut Checks::new(1));
        assert_eq!(hs(&mut st).dom.as_ref().unwrap().sorted, LIVE_MOST + 32);
    }

    #[test]
    fn r3_polls_across_short_merges_and_activations() {
        struct Refuse<'a> {
            core: &'a [Ex],
            polls: std::cell::Cell<usize>,
        }
        impl Sink for Refuse<'_> {
            fn me(&mut self, _: Concl) {
                panic!("unexpected conclusion")
            }
            fn send(&mut self, _: Ex, _: Concl) {
                panic!("unexpected message")
            }
            fn borrowed_core(&self, _: Ex) -> Option<&[Ex]> {
                Some(self.core)
            }
            fn go_on(&self) -> bool {
                self.polls.set(self.polls.get() + 1);
                false
            }
        }
        let (ix, cs) = index(14);
        let mut st = State::default();
        hs(&mut st).alls.push((0, cs[0]));
        // One collection, one duplicate filler and fourteen core entries per flush.
        for expected in [0, 1] {
            let mut out = Refuse {
                core: &cs,
                polls: Default::default(),
            };
            let mut flush = FlushSends::new(TOP, &mut out);
            assert!(!flush_r3::<_, false>(
                &ix,
                &mut st,
                &[(0, 99)],
                &mut flush.sends,
                flush.out
            ));
            drop(flush);
            assert_eq!(out.polls.get(), expected);
        }
    }

    #[test]
    fn filler_masks_match_exact_superroles_even_when_role_ids_collide() {
        let all: Vec<Role> = (0..32).map(|i| 10 + i * 64).collect();
        let mask =
            |r, sup: &[Role]| applicable_roles(r, sup, &all, &mut 0, &Polled::new()).unwrap();
        assert_eq!(mask(1, &[1, 10, 74]), 3);
        assert_eq!(mask(2, &[2, 10, 74]), 3);
        assert_eq!(mask(74, &[]), 2);
        assert_eq!(mask(10 + 31 * 64, &[]), 1 << 31);
        assert_eq!(mask(10 + 32 * 64, &[]), 0);
    }

    #[test]
    fn r3_mask_and_filler_scans_share_the_poll_remainder() {
        let roles: Vec<Role> = (0..32).collect();
        for start in 0..POLL {
            // A full mask must reach the first poll exactly at the boundary,
            // even when no work was carried in from the previous flush.
            for len in [POLL - start, roles.len()] {
                let mut work = start;
                assert_eq!(
                    applicable_roles(0, &[], &roles[..len], &mut work, &Checks::new(0)),
                    Err(())
                );
                assert_eq!(work, POLL, "initial remainder {start}");
            }

            // Allow that poll, then cancel on the next one during collection.
            let out = Checks::new(1);
            let mut work = start;
            assert_eq!(applicable_roles(0, &[], &roles, &mut work, &out), Ok(1));
            for _ in 1..POLL - start {
                proof_step(&mut work, &out).unwrap();
            }
            assert_eq!(proof_step(&mut work, &out), Err(()));
            assert_eq!(work, 2 * POLL);
        }
    }

    #[test]
    fn r3_merges_sorted_cores_with_overlapping_unordered_fillers() {
        struct Merge<'a> {
            before: &'a [Ex],
            result: Vec<Ex>,
        }
        impl Sink for Merge<'_> {
            fn me(&mut self, _: Concl) {}
            fn send(&mut self, _: Ex, _: Concl) {}
            fn borrowed_core(&self, _: Ex) -> Option<&[Ex]> {
                Some(self.before)
            }
            fn conjunction(&mut self, core: &[Ex]) -> Option<Ex> {
                self.result.extend_from_slice(core);
                Some(100)
            }
        }
        let (ix, cs) = index(6);
        let mut st = State::default();
        hs(&mut st)
            .alls
            .extend([cs[4], cs[0], TOP, cs[3], cs[2], cs[0]].map(|e| (0, e)));
        let mut out = Merge {
            before: &[cs[1], cs[3], cs[5]],
            result: Vec::new(),
        };
        let mut flush = FlushSends::new(TOP, &mut out);
        assert!(flush_r3::<_, false>(
            &ix,
            &mut st,
            &[(0, 99)],
            &mut flush.sends,
            flush.out
        ));
        drop(flush);
        assert_eq!(out.result, cs);
    }

    #[test]
    fn r3_scratch_refuses_growth_before_sending_and_releases_on_exit() {
        #[derive(Default)]
        struct Limited {
            remaining: usize,
            held: usize,
            refused: bool,
            sent: bool,
        }
        impl Sink for Limited {
            fn send(&mut self, _: Ex, _: Concl) {
                self.sent = true;
            }
            fn me(&mut self, _: Concl) {
                self.sent = true;
            }
            fn conjunction(&mut self, _: &[Ex]) -> Option<Ex> {
                Some(100)
            }
            fn admit_data(&mut self, bytes: usize) -> bool {
                if self.remaining == 0 {
                    self.refused = true;
                    return false;
                }
                self.remaining -= 1;
                self.held += bytes;
                true
            }
            fn release_data(&mut self, bytes: usize) {
                self.held -= bytes;
            }
            fn stopped(&self) -> bool {
                self.refused
            }
        }
        let mut it = Interner::new();
        let cs: Vec<_> = (0..520)
            .map(|i| it.class(&Class::new(format!("urn:scratch:{i}"))))
            .collect();
        let target = it.node(Node::Conj(cs[0], cs[1]));
        let mut ix = Index::build(&Axioms::default(), &mut it, None, &|| false).unwrap();
        ix.horn = index(520).0.horn;
        ix.horn.as_mut().unwrap().base = it.nodes.len() as Ex;
        let mut st = State::default();
        hs(&mut st).alls.extend(cs[2..].iter().map(|&e| (0, e)));
        // Refuse each successive allocation, including the stack spill and its growth, the flattening
        // stack and output, and finally the combined core.
        for remaining in 0..16 {
            let mut out = Limited {
                remaining,
                ..Default::default()
            };
            let mut flush = FlushSends::new(TOP, &mut out);
            let sent =
                flush_r3::<_, false>(&ix, &mut st, &[(0, target)], &mut flush.sends, flush.out);
            drop(flush);
            assert_eq!(out.held, 0);
            if !out.refused {
                assert!(remaining >= 6 && sent && out.sent);
                return;
            }
            assert!(!sent && !out.sent);
        }
        panic!("no successful flush");
    }

    #[test]
    fn common_fillers_preserve_membership_across_bucket_overflow() {
        let mut out = Checks::new(usize::MAX);
        {
            let mut scratch = Scratch::new(&mut out);
            let mut common = Common::new();
            for e in (0..1024).chain([Ex::MAX]) {
                assert!(!common.contains(e));
                assert!(common.insert(e, &mut scratch).unwrap());
            }
            for e in (0..1024).chain([Ex::MAX]) {
                assert!(common.contains(e));
                assert!(!common.insert(e, &mut scratch).unwrap());
            }
            assert!(!common.contains(1024));
        }
        assert!(out.reserved > 0);
        assert_eq!(out.reserved, out.released);
    }

    #[derive(Default)]
    struct WitnessBudget {
        remaining: usize,
        requests: Vec<usize>,
        overflow: bool,
    }

    impl Sink for WitnessBudget {
        fn send(&mut self, _: Ex, _: Concl) {}
        fn me(&mut self, _: Concl) {}
        fn admit_data(&mut self, bytes: usize) -> bool {
            self.requests.push(bytes);
            let Some(left) = self.remaining.checked_sub(bytes) else {
                return false;
            };
            self.remaining = left;
            true
        }
        fn release_data(&mut self, bytes: usize) {
            self.remaining += bytes;
        }
        fn speculative_overflow(&mut self) {
            self.overflow = true;
        }
    }

    fn select_with_budget(
        matching: usize,
        other_roles: Role,
        budget: usize,
    ) -> (Result<bool, ()>, Vec<usize>) {
        select_with_fillers_and_budget(matching, other_roles, false, budget)
    }

    fn select_with_fillers_and_budget(
        matching: usize,
        other_roles: Role,
        with_filler: bool,
        budget: usize,
    ) -> (Result<bool, ()>, Vec<usize>) {
        let (ix, cs) = index(matching);
        let mut links = Small::default();
        for r in 1..=other_roles {
            links.insert((r, cs[0]));
        }
        for &c in &cs {
            links.insert((0, c));
        }
        let (prefix, tail) = links.list.split_at(other_roles as usize);
        let batch = Witnesses {
            ix: &ix,
            subs: &Default::default(),
            links: &links,
            prefix,
            tail,
        };
        let mut out = WitnessBudget {
            remaining: budget,
            ..Default::default()
        };
        let mut flags = vec![0; links.list.len()];
        let mut flush = FlushSends::new(TOP, &mut out);
        let fillers = if with_filler { &cs[..1] } else { &[] };
        let result = batch.select(0, fillers, &mut flags, &mut flush.sends, &mut 0, flush.out);
        drop(flush);
        assert_eq!(out.remaining, budget);
        assert!(!out.overflow);
        (result, out.requests)
    }

    #[test]
    fn witness_selection_releases_closure_stack_before_index_keys() {
        let spill = 64 * size_of::<(usize, Ex, usize)>();
        let keys = 64 * size_of::<Ex>();
        let (res, reqs) = select_with_fillers_and_budget(64, 0, true, spill + keys);
        assert_eq!(res, Ok(false));
        assert_eq!(reqs.first(), Some(&spill));
        assert_eq!(reqs.last(), Some(&keys));
        assert!(reqs.len() >= 3);
    }

    #[test]
    fn witness_selection_charges_only_the_pairwise_spill_after_sixteen() {
        let spill = 17 * size_of::<(usize, Ex, usize)>();
        assert_eq!(select_with_budget(16, 0, 0), (Ok(false), vec![]));
        assert_eq!(select_with_budget(17, 0, spill - 1), (Err(()), vec![spill]));
        assert_eq!(select_with_budget(17, 0, spill), (Ok(false), vec![spill]));
    }

    #[test]
    fn witness_selection_ignores_unrelated_roles_on_a_zero_budget() {
        assert_eq!(select_with_budget(1, 99_999, 0), (Ok(false), vec![]));
    }

    #[test]
    fn witness_selection_charges_index_keys_only_for_ranked_links() {
        let spill = (64 + 9) * size_of::<(usize, Ex, usize)>();
        let keys = 64 * size_of::<Ex>();
        assert_eq!(
            select_with_budget(64, 9, spill + keys - 1),
            (Err(()), vec![spill, keys])
        );
        assert_eq!(
            select_with_budget(64, 9, spill + keys),
            (Ok(false), vec![spill, keys])
        );
    }

    #[test]
    fn witness_buffer_releases_admission_when_reservation_fails() {
        // The byte count fits usize but exceeds Vec's allocation limit.
        let bytes = isize::MAX as usize + 1;
        let mut out = WitnessBudget {
            remaining: bytes,
            ..Default::default()
        };
        assert!(Scratch::new(&mut out).try_vec::<u8>(bytes).is_err());
        assert!(out.overflow);
        assert_eq!(out.requests, [bytes]);
        assert_eq!(out.remaining, bytes);
    }

    #[test]
    fn witness_selection_stops_at_the_first_32_links_and_releases_its_batch() {
        let (ix, cs) = index(300);
        let mut links = Small::default();
        let subs = super::super::saturate::Subs::default();
        for &c in &cs {
            links.insert((0, c));
        }
        let batch = Witnesses {
            ix: &ix,
            subs: &subs,
            links: &links,
            prefix: &links.list,
            tail: &[],
        };
        let mut flags = vec![0; cs.len()];
        let mut out = Checks::new(0);
        let mut work = 0;
        let mut flush = FlushSends::new(TOP, &mut out);
        assert!(
            batch
                .select(
                    0,
                    &[cs[0]],
                    &mut flags,
                    &mut flush.sends,
                    &mut work,
                    flush.out
                )
                .is_err()
        );
        drop(flush);
        assert_eq!(work, 32);
        assert!(out.reserved > 0);
        assert_eq!(out.reserved, out.released);
    }

    #[test]
    fn recursive_witness_needs_one_link_covering_the_whole_residual_core() {
        struct ProofSink(Vec<Ex>);
        impl Sink for ProofSink {
            fn me(&mut self, _: Concl) {}
            fn send(&mut self, _: Ex, _: Concl) {}
            fn borrowed_core(&self, _: Ex) -> Option<&[Ex]> {
                Some(&self.0)
            }
        }
        let (ix, cs) = index(4);
        let mut links = Small::default();
        links.insert((0, cs[0]));
        links.insert((0, cs[1]));
        let mut subs = super::super::saturate::Subs::default();
        for &e in &cs {
            subs.insert(e);
        }
        let batch = Witnesses {
            ix: &ix,
            subs: &subs,
            links: &links,
            prefix: &links.list,
            tail: &[],
        };
        let out = ProofSink(cs.clone());
        assert!(!batch.recursive(100, 0, &cs[2..], &mut 0, &out).unwrap());
        assert!(batch.recursive(100, 0, &cs[1..], &mut 0, &out).unwrap());
        assert!(!batch.recursive(100, 1, &cs[1..], &mut 0, &out).unwrap());
    }

    #[test]
    fn dominance_keeps_one_signature_per_live_target_across_the_cutoff() {
        let (ix, cs) = index(LIVE_MOST + 1);
        let mut st = State::default();
        let mut out = Checks::new(usize::MAX);
        for (i, &c) in cs.iter().enumerate() {
            hs(&mut st).succ.insert((0, c));
            if i + 2 >= LIVE_MOST {
                sync(&ix, &mut st, &mut out);
                let d = hs(&mut st).dom.as_ref().unwrap();
                assert_eq!(d.live.len(), i + 1);
                assert_eq!(d.signatures.len(), d.live.len());
                for (&(_, target), &sig) in d.live.iter().zip(&d.signatures) {
                    assert_eq!(sig, signature(&[target]));
                }
                assert_eq!(out.reserved - out.released, d.bytes());
            }
        }
    }

    #[test]
    fn retained_pairs_admit_growth_and_poll_duplicates_before_allocating() {
        let mut out = Checks::new(usize::MAX);
        let mut pairs = Vec::new();
        for n in 0..POLL {
            assert!(queue_pair(&mut pairs, (0, n as Ex), &mut out));
        }
        let bytes = pairs.capacity() * size_of::<(Role, Ex)>();
        assert_eq!(out.reserved - out.released, bytes);
        assert!(queue_pair(&mut pairs, (0, 1), &mut out));
        assert_eq!(pairs.len(), POLL);
        out.left.set(0);
        assert!(!queue_pair(&mut pairs, (0, POLL as Ex), &mut out));
        assert_eq!(pairs.len(), POLL);
        drop(PairBatch::take(&mut pairs, &mut out));
        assert_eq!(out.reserved, out.released);
    }

    /// Only the live IDs, signatures and dominated pairs stay charged to a source.
    #[test]
    fn the_sort_charges_what_it_keeps() {
        let mut it = Interner::new();
        let cs: Vec<Ex> = (0..101)
            .map(|k| it.class(&Class::new(format!("urn:dominate:c{k}"))))
            .collect();
        let conj = |it: &mut Interner, of: &[Ex]| {
            of[1..]
                .iter()
                .fold(of[0], |a, &b| it.node(Node::Conj(a, b)))
        };
        let k = conj(&mut it, &cs[..100]);
        let k2 = conj(&mut it, &cs);
        let mut ix = Index::build(&Axioms::default(), &mut it, None, &|| false).unwrap();
        ix.horn = Some(Box::new(HornIx {
            flags: Vec::new(),
            base: it.nodes.len() as Ex,
            dominate: true,
            recursive_existentials: false,
            share_successors: false,
            dead: Vec::new(),
            uncounted: Vec::new(),
            top_atmost: Vec::new(),
            body_exist: Vec::new(),
            blocks: Default::default(),
            defer: None,
        }));
        let mut st = State::default();
        let mut out = Checks::new(usize::MAX);
        for &c in &cs[..100] {
            hs(&mut st).succ.insert((0, c));
        }
        sync(&ix, &mut st, &mut out);
        assert_eq!(
            out.reserved - out.released,
            hs(&mut st).dom.as_ref().unwrap().bytes()
        );
        // owl:Thing's successor is dominated and takes its entry alone
        hs(&mut st).succ.insert((0, TOP));
        sync(&ix, &mut st, &mut out);
        assert_eq!(
            out.reserved - out.released,
            hs(&mut st).dom.as_ref().unwrap().bytes()
        );
        // the conjunction of the hundred classes dominates them, and that of all of them
        // dominates it, leaving one signature
        hs(&mut st).succ.insert((0, k));
        hs(&mut st).succ.insert((0, k2));
        sync(&ix, &mut st, &mut out);
        let d = st.extra.as_ref().unwrap().horn.dom.as_deref().unwrap();
        assert_eq!(d.live.len(), 1);
        assert_eq!(d.signatures, [signature(&cs)]);
        assert_eq!(out.reserved - out.released, d.bytes());
    }

    /// A sink whose count, like the run's, stops at zero on a release.
    struct Held(usize);

    impl Sink for Held {
        fn send(&mut self, _: Ex, _: Concl) {}
        fn me(&mut self, _: Concl) {}
        fn reserve_data(&mut self, bytes: usize) -> bool {
            self.0 += bytes;
            true
        }
        fn release_data(&mut self, bytes: usize) {
            self.0 = self.0.saturating_sub(bytes);
        }
        fn core(&self, ix: &Index, e: Ex, out: &mut Vec<Ex>) {
            out.clear();
            super::super::saturate::flatten(ix, e, out);
        }
    }

    /// Several compactions in the same sort keep only the final live signature.
    #[test]
    fn compaction_charges_only_metadata() {
        let mut it = Interner::new();
        let cs: Vec<Ex> = (0..40)
            .map(|k| it.class(&Class::new(format!("urn:dominate:c{k}"))))
            .collect();
        let conj = |it: &mut Interner, of: &[Ex]| {
            of[1..]
                .iter()
                .fold(of[0], |a, &b| it.node(Node::Conj(a, b)))
        };
        // twenty conjunctions of two classes, ten of four, which dominate them, and the
        // conjunction of all forty, which dominates those, come in one sort
        let mut parts: Vec<Ex> = cs.chunks(2).map(|c| conj(&mut it, c)).collect();
        parts.extend(cs.chunks(4).map(|c| conj(&mut it, c)).collect::<Vec<_>>());
        parts.push(conj(&mut it, &cs));
        let mut ix = Index::build(&Axioms::default(), &mut it, None, &|| false).unwrap();
        ix.horn = Some(Box::new(HornIx {
            flags: Vec::new(),
            base: it.nodes.len() as Ex,
            dominate: true,
            recursive_existentials: false,
            share_successors: false,
            dead: Vec::new(),
            uncounted: Vec::new(),
            top_atmost: Vec::new(),
            body_exist: Vec::new(),
            blocks: Default::default(),
            defer: None,
        }));
        let mut st = State::default();
        for &m in &parts {
            hs(&mut st).succ.insert((0, m));
        }
        let mut out = Held(0);
        sync(&ix, &mut st, &mut out);
        let d = st.extra.as_ref().unwrap().horn.dom.as_deref().unwrap();
        assert_eq!(d.live.len(), 1);
        assert_eq!(d.signatures, [signature(&cs)]);
        assert_eq!(out.0, d.bytes());
    }

    #[derive(Default)]
    struct Capture {
        sent: Vec<(Ex, Concl)>,
        own: Vec<Concl>,
    }

    impl Sink for Capture {
        fn send(&mut self, to: Ex, c: Concl) {
            self.sent.push((to, c));
        }
        fn me(&mut self, c: Concl) {
            self.own.push(c);
        }
        fn core(&self, ix: &Index, e: Ex, out: &mut Vec<Ex>) {
            out.clear();
            super::super::saturate::flatten(ix, e, out);
        }
    }

    #[test]
    fn repeat_flush_revisits_subroles_and_new_links_only() {
        #[derive(Default)]
        struct Seen(Vec<Role>);
        impl Sink for Seen {
            fn send(&mut self, _: Ex, _: Concl) {
                unreachable!()
            }
            fn me(&mut self, c: Concl) {
                if let Concl::Succ(r, _) = c {
                    self.0.push(r);
                }
            }
            fn core(&self, _: &Index, e: Ex, out: &mut Vec<Ex>) {
                out.clear();
                out.push(e);
            }
            fn conjunction(&mut self, core: &[Ex]) -> Option<Ex> {
                Some(core[0])
            }
        }
        let (mut ix, cs) = index(8);
        ix.horn.as_mut().unwrap().dominate = false;
        ix.roles.sup = vec![vec![0], vec![1, 2], vec![2]];
        let mut st = State::default();
        let h = hs(&mut st);
        h.alls.extend([(0, cs[0]), (1, cs[1])]);
        h.succ.insert((0, cs[2]));
        h.succ.insert((1, cs[3]));
        h.dirty = true;
        let mut sink = Seen::default();
        flush(&ix, cs[4], &mut st, &mut sink);
        assert_eq!(sink.0, [0, 1]);
        let h = hs(&mut st);
        h.alls.push((2, cs[5]));
        h.succ.insert((0, cs[6]));
        h.dirty = true;
        sink.0.clear();
        flush(&ix, cs[4], &mut st, &mut sink);
        assert_eq!(sink.0, [1, 0]);
        hs(&mut st).forget_dominance();
        hs(&mut st).dirty = true;
        sink.0.clear();
        flush(&ix, cs[4], &mut st, &mut sink);
        assert_eq!(sink.0, [0, 1, 0]);
    }

    #[test]
    fn filler_cache_resolves_collisions_and_never_reuses_unfinished_results() {
        let mut entry = FillerEntry::default();
        let mut first = [3, 9, 4, 3, 5, 4, 6, 8];
        let mut second = [3, 2, 4, 3, 5, 4, 6, 8];
        assert_eq!(FillerEntry::slot(&first), FillerEntry::slot(&second));
        assert_eq!(entry.lookup(&mut first), None);
        entry.finish(first.len(), &[3, 6]);
        let mut hit = first;
        assert_eq!(entry.lookup(&mut hit), Some(2));
        assert_eq!(&hit[..2], &[3, 6]);
        assert_eq!(entry.lookup(&mut second), None);
        assert_eq!(entry.lookup(&mut second), None);
        entry.finish(second.len(), &[]);
        assert_eq!(entry.lookup(&mut second), Some(0));
        assert_eq!(entry.lookup(&mut first), None);
    }

    #[test]
    fn compact_fillers_matches_pairwise_with_sparse_and_cyclic_proofs() {
        struct Proofs(Vec<Vec<Ex>>);
        impl Sink for Proofs {
            fn me(&mut self, _: Concl) {
                unreachable!()
            }
            fn send(&mut self, _: Ex, _: Concl) {
                unreachable!()
            }
            fn core(&self, _: &Index, _: Ex, _: &mut Vec<Ex>) {
                unreachable!()
            }
            fn proven(&self, e: Ex) -> Option<&[Ex]> {
                Some(&self.0[e as usize])
            }
        }
        let (ix, cs) = index(768);
        let mut p = Proofs(vec![Vec::new(); 1024]);
        for (i, row) in p.0.iter_mut().enumerate() {
            for &v in &cs {
                if i.is_multiple_of(17) || (i + v as usize).is_multiple_of(13) {
                    row.push(v);
                }
            }
        }
        p.0[TOP as usize] = vec![cs[1]];
        for a in [TOP, cs[0], cs[17], 1023] {
            for b in 0..1024 {
                assert_eq!(
                    proves(&p, a, b),
                    a == b || b == TOP || p.0[a as usize].contains(&b)
                );
            }
        }
        for n in (8..=65).chain([127, 128, 129, 191, 192, 193, 255, 256]) {
            let mut fs: Vec<_> = cs.iter().step_by(3).take(n).copied().collect();
            let mut want = Vec::new();
            for &v in &fs {
                if !proves(&p, TOP, v) && !want.iter().any(|&a| proves(&p, a, v)) {
                    want.retain(|&a| !proves(&p, v, a));
                    want.push(v);
                }
            }
            let end = if n <= 64 {
                compact_fillers::<1, 64>(&ix, &mut fs, &mut 0, &p)
            } else {
                compact_fillers::<4, 256>(&ix, &mut fs, &mut 0, &p)
            }
            .unwrap();
            assert_eq!(&fs[..end], want);
        }
    }

    #[test]
    fn sparse_votes_retract_displaced_supporters_and_preserve_order() {
        struct Rows(Vec<Vec<Ex>>);
        impl Sink for Rows {
            fn me(&mut self, _: Concl) {
                unreachable!()
            }
            fn send(&mut self, _: Ex, _: Concl) {
                unreachable!()
            }
            fn proven(&self, e: Ex) -> Option<&[Ex]> {
                self.0.get(e as usize).map(Vec::as_slice)
            }
        }
        let (ix, cs) = index(1024);
        let mut p = Rows(vec![Vec::new(); 2048]);
        p.0[TOP as usize] = vec![cs[3]];
        for (i, &v) in cs.iter().enumerate() {
            let row = &mut p.0[v as usize];
            if i % 4 == 0 {
                row.push(cs[i + 2]);
            } else if i % 4 == 1 {
                row.push(cs[i - 1]);
            }
            if i >= 8 {
                row.extend((0..7).map(|j| cs[(i * 137 + j * 29) % cs.len()]));
            }
            row.sort_unstable();
            row.dedup();
        }
        for n in [257, 512, 1024] {
            let mut fs = cs[..n].to_vec();
            let mut want = Vec::new();
            for &v in &fs {
                if !proves(&p, TOP, v) && !want.iter().any(|&a| proves(&p, a, v)) {
                    want.retain(|&a| !proves(&p, v, a));
                    want.push(v);
                }
            }
            let end = sparse_fillers(&ix, &mut fs, &mut 0, &p).unwrap().unwrap();
            assert_eq!(&fs[..end], want);
        }
    }

    /// `HornIx::top_atmost` triggers R6 in `back` (without `st.extra` when a loop holds),
    /// skips leaf contexts with neither loops nor successors, and triggers R5/R7 via
    /// `atmost_at` without storing a copy in `HornSt::atmost`.
    #[test]
    fn top_atmost_drives_back_and_skips_leaf_contexts() {
        let mut it = Interner::new();
        let me = it.class(&Class::new("urn:top_atmost:me"));
        let pred = it.class(&Class::new("urn:top_atmost:pred"));
        let mut ix = Index::build(&Axioms::default(), &mut it, None, &|| false).unwrap();
        ix.roles.sup = vec![vec![0], vec![1]];
        ix.roles.inv = vec![1, 0];
        ix.horn = Some(Box::new(HornIx {
            flags: vec![0; it.nodes.len()],
            base: it.nodes.len() as Ex,
            dominate: false,
            recursive_existentials: false,
            share_successors: false,
            dead: Vec::new(),
            uncounted: Vec::new(),
            top_atmost: vec![(0, TOP)],
            body_exist: Vec::new(),
            blocks: Default::default(),
            defer: None,
        }));
        // Leaf context with no loops and no successors: `back` does not allocate `extra`.
        let mut leaf = State::default();
        let mut out = Capture::default();
        back(&ix, me, &mut leaf, pred, 1, &mut out);
        assert!(leaf.extra.is_none());
        assert!(out.sent.is_empty());

        // Context with a loop on role 0 and no `extra`: `top_atmost` still triggers R6.
        let mut looped = State::default();
        looped.loops.push(0);
        back(&ix, me, &mut looped, pred, 1, &mut out);
        assert!(
            out.sent.contains(&(pred, Concl::Loop(0))),
            "R6 must read top_atmost even when HornSt::atmost is empty"
        );
        // `at_most` for a lifted restriction is a no-op and does not allocate `extra`.
        let mut fresh = State::default();
        at_most(&ix, me, &mut fresh, 0, TOP, &mut out);
        assert!(fresh.extra.is_none());
    }

    /// Level 8 skips R3 sends to nominal successors already covered by R4 over `st.back`,
    /// avoids resending already-flushed universal prefixes on later `dirty` flushes, and
    /// still delivers old universals to new nominal successors and new universals to old
    /// ones.
    #[test]
    fn nominal_r3_fast_path_skips_r4_covered_and_tracks_flushed_prefix() {
        let mut it = Interner::new();
        let ind =
            |name: &str| crate::model::Individual::Named(crate::model::NamedIndividual::new(name));
        let a = it.individual(&ind("urn:nom:a"));
        let b1 = it.individual(&ind("urn:nom:b1"));
        let b2 = it.individual(&ind("urn:nom:b2"));
        let c1 = it.class(&Class::new("urn:nom:C1"));
        let c2 = it.class(&Class::new("urn:nom:C2"));
        let c3 = it.class(&Class::new("urn:nom:C3"));
        let mut ix = Index::build(&Axioms::default(), &mut it, None, &|| false).unwrap();
        ix.roles.sup = vec![vec![0], vec![1]];
        ix.roles.inv = vec![1, 0];
        ix.horn = Some(Box::new(HornIx {
            flags: vec![0; it.nodes.len()],
            base: it.nodes.len() as Ex,
            dominate: false,
            recursive_existentials: false,
            share_successors: false,
            dead: Vec::new(),
            uncounted: Vec::new(),
            top_atmost: Vec::new(),
            body_exist: Vec::new(),
            blocks: Default::default(),
            defer: None,
        }));
        let mut st = State {
            real: true,
            ..State::default()
        };
        // b1 has a backward link under role 1 (inverse of 0), so R4 covers ∀0.c1 for b1.
        st.back.push((1, Small::default()));
        st.back[0].1.insert(b1);
        let mut out = Capture::default();
        forall(&ix, a, &mut st, 0, c1, &mut out);
        assert!(
            out.sent.contains(&(b1, Concl::Sub(c1))),
            "R4 sends c1 to b1"
        );
        out.sent.clear();

        // Adding successor (0, b1): covered by R4, so level 8 does not queue R3 pending.
        succ(&ix, a, &mut st, 0, b1, true, &mut out);
        assert!(
            !flush(&ix, a, &mut st, &mut out),
            "R4-covered nominal successor needs no R3 flush"
        );
        assert!(out.sent.is_empty());
        out.sent.clear();

        // Adding uncovered nominal successor (0, b2): R3 sends c1 to b2.
        succ(&ix, a, &mut st, 0, b2, true, &mut out);
        assert!(flush(&ix, a, &mut st, &mut out));
        assert_eq!(out.sent, vec![(b2, Concl::Sub(c1))]);
        out.sent.clear();

        // Now force a dirty flush by deriving ∀0.c2: R4 sends c2 to b1, and at level 8 R3
        // sends c1, c2 to b2 and advances flushed_alls/flushed_succ.
        forall(&ix, a, &mut st, 0, c2, &mut out);
        assert_eq!(out.sent, vec![(b1, Concl::Sub(c2))]);
        out.sent.clear();
        assert!(flush(&ix, a, &mut st, &mut out));
        assert_eq!(
            out.sent,
            vec![(b2, Concl::Sub(c1)), (b2, Concl::Sub(c2))],
            "first dirty flush advances flushed_alls/flushed_succ"
        );
        out.sent.clear();

        // A third universal ∀0.c3 on a later dirty flush must send only c3 to b2 at level 8,
        // not resend c1 or c2.
        forall(&ix, a, &mut st, 0, c3, &mut out);
        assert_eq!(out.sent, vec![(b1, Concl::Sub(c3))]);
        out.sent.clear();
        assert!(flush(&ix, a, &mut st, &mut out));
        assert_eq!(
            out.sent,
            vec![(b2, Concl::Sub(c3))],
            "second dirty flush sends only the new universal c3 to b2"
        );
    }

    /// A sink that defers R4 sends (like real saturation) and cancels on its first `go_on`
    /// poll during an all-covered nominal R3 scan.
    struct CancelOnFirstPoll {
        checks: std::cell::Cell<usize>,
        sent: Vec<(Ex, Concl)>,
    }

    impl CancelOnFirstPoll {
        fn new() -> Self {
            Self {
                checks: std::cell::Cell::new(0),
                sent: Vec::new(),
            }
        }
    }

    impl Sink for CancelOnFirstPoll {
        fn send(&mut self, to: Ex, c: Concl) {
            self.sent.push((to, c));
        }
        fn me(&mut self, _: Concl) {}
        fn defer(&mut self) -> bool {
            true
        }
        fn go_on(&self) -> bool {
            self.checks.set(self.checks.get() + 1);
            false
        }
        fn core(&self, ix: &Index, e: Ex, out: &mut Vec<Ex>) {
            out.clear();
            super::super::saturate::flatten(ix, e, out);
        }
    }

    /// Level 8 coverage scans in `forall`, `flush` (all-covered no-send path) and `succ`
    /// must poll `out.go_on()` before visiting the full N x M product, and an interrupted
    /// flush must not advance `(flushed_alls, flushed_succ)`.
    #[test]
    fn nominal_r3_all_covered_scans_poll_and_do_not_advance_flushed_prefix() {
        let n_succ = 64usize;
        let m_irrel = 64usize;
        let full_product = n_succ * (m_irrel + 1);

        let mut it = Interner::new();
        let ind =
            |name: &str| crate::model::Individual::Named(crate::model::NamedIndividual::new(name));
        let me = it.individual(&ind("urn:poll:me"));
        let noms: Vec<Ex> = (0..n_succ)
            .map(|k| it.individual(&ind(&format!("urn:poll:n{k}"))))
            .collect();
        let extra_nom = it.individual(&ind("urn:poll:extra"));
        let cs: Vec<Ex> = (0..n_succ)
            .map(|k| it.class(&Class::new(format!("urn:poll:C{k}"))))
            .collect();

        let n_roles = m_irrel + 2;
        let mut ix = Index::build(&Axioms::default(), &mut it, None, &|| false).unwrap();
        ix.roles.sup = (0..n_roles as Role).map(|r| vec![r]).collect();
        ix.roles.inv = vec![super::super::index::NO_ROLE; n_roles];
        ix.roles.inv[0] = 1;
        ix.roles.inv[1] = 0;
        ix.horn = Some(Box::new(HornIx {
            flags: vec![0; it.nodes.len()],
            base: it.nodes.len() as Ex,
            dominate: false,
            recursive_existentials: false,
            share_successors: false,
            dead: Vec::new(),
            uncounted: Vec::new(),
            top_atmost: Vec::new(),
            body_exist: Vec::new(),
            blocks: Default::default(),
            defer: None,
        }));

        let mut st = State {
            real: true,
            ..State::default()
        };
        // M irrelevant backward-role buckets ahead of bucket 1 (the inverse of role 0).
        for r in 2..n_roles as Role {
            let mut s = Small::default();
            s.insert(me);
            st.back.push((r, s));
        }
        let mut covered = Small::default();
        for &n in &noms {
            covered.insert(n);
        }
        covered.insert(extra_nom);
        st.back.push((1, covered));
        {
            let h = hs(&mut st);
            for &n in &noms {
                h.succ.insert((0, n));
            }
        }

        // 1. `forall`: all N nominal successors are covered by R4 over M+1 buckets.
        reset_r4_back_visits();
        let mut out = CancelOnFirstPoll::new();
        forall(&ix, me, &mut st, 0, cs[0], &mut out);
        let forall_visits = r4_back_visits();
        assert!(
            out.checks.get() >= 1,
            "forall all-covered scan must poll out.go_on()"
        );
        assert!(
            forall_visits < full_product,
            "forall must stop before full product ({full_product}), visited {forall_visits}"
        );
        assert!(!hs(&mut st).dirty);

        // 2. `flush` on all-covered dirty scan (`nom_fs.is_empty()`): must stop early and
        //    leave `(flushed_alls, flushed_succ)` unadvanced.
        {
            let h = hs(&mut st);
            h.dirty = true;
            h.flushed_alls = 0;
            h.flushed_succ = 0;
        }
        reset_r4_back_visits();
        let mut out = CancelOnFirstPoll::new();
        let sent = flush(&ix, me, &mut st, &mut out);
        let flush_visits = r4_back_visits();
        assert!(!sent);
        assert!(
            out.checks.get() >= 1,
            "flush all-covered scan must poll out.go_on()"
        );
        assert!(
            flush_visits < full_product,
            "flush must stop before full product ({full_product}), visited {flush_visits}"
        );
        assert_eq!(
            (hs(&mut st).flushed_alls, hs(&mut st).flushed_succ),
            (0, 0),
            "interrupted flush must never advance flushed_alls or flushed_succ"
        );

        // 3. `succ`: K covered universals over M+1 buckets.
        {
            let h = hs(&mut st);
            h.dirty = false;
            for &c in &cs[1..] {
                h.alls.push((0, c));
            }
        }
        reset_r4_back_visits();
        let mut out = CancelOnFirstPoll::new();
        succ(&ix, me, &mut st, 0, extra_nom, true, &mut out);
        let succ_visits = r4_back_visits();
        assert!(
            out.checks.get() >= 1,
            "succ all-covered scan must poll out.go_on()"
        );
        assert!(
            succ_visits < full_product,
            "succ must stop before full product ({full_product}), visited {succ_visits}"
        );
    }

    #[test]
    fn holder_blocks_shadow_set_parity_across_horn_sroiq_and_defer_modes() {
        use super::super::horn::{DeferStates, with_defer_states, with_holder_blocks};
        use super::super::{Limits, Saturation};
        use crate::model::{AxiomKind, Class};
        use crate::ofn_read;
        use std::collections::BTreeSet;

        // Comprehensive Horn-SROIQ fixtures exercising:
        // 1. Inverses, symmetric properties, transitive + 3-step chains, absorbed fillers,
        //    and deferred-state unfoldings.
        // 2. Nominals, ObjectHasValue, ObjectOneOf, HasKey, universal role, and at-most
        //    cardinalities.
        // 3. Impure universals: universal as conjunction operand, universal as AtMost1
        //    filler, and ontology unfolded universal coinciding with a made universal.
        let fixtures: &[(&str, &str)] = &[
            (
                "chains_inverses_symmetric_absorbed",
                "Prefix(:=<http://ex.org/hb1#>)
Ontology(
  TransitiveObjectProperty(:part_of)
  InverseObjectProperties(:part_of :has_part)
  SymmetricObjectProperty(:sym)
  SubObjectPropertyOf(ObjectPropertyChain(:p1 :p2 :p3) :long_chain)
  InverseObjectProperties(:long_chain :long_chain_inv)
  SubClassOf(:A ObjectSomeValuesFrom(:part_of :B))
  SubClassOf(:B ObjectSomeValuesFrom(:part_of :C))
  SubClassOf(:A ObjectAllValuesFrom(:part_of :AbsorbedLeaf))
  SubClassOf(:A ObjectAllValuesFrom(:part_of :ActiveFiller))
  SubClassOf(:ActiveFiller :ActiveOut)
  SubClassOf(:C ObjectAllValuesFrom(:has_part :BackTag))
  SubClassOf(:C ObjectSomeValuesFrom(:sym :S1))
  SubClassOf(:S1 ObjectAllValuesFrom(:sym :SymBack))
  SubClassOf(:X ObjectSomeValuesFrom(:p1 :Y))
  SubClassOf(:Y ObjectSomeValuesFrom(:p2 :Z))
  SubClassOf(:Z ObjectSomeValuesFrom(:p3 :W))
  SubClassOf(:X ObjectAllValuesFrom(:long_chain :ChainHit))
  SubClassOf(:W ObjectAllValuesFrom(:long_chain_inv :ChainBack))
  EquivalentClasses(:MembraneBounded ObjectIntersectionOf(:C ObjectSomeValuesFrom(:has_part :A)))
  SubClassOf(:MembraneBounded :MBOut)
)",
            ),
            (
                "nominals_haskey_atmost_universal_role",
                "Prefix(:=<http://ex.org/hb2#>)
Prefix(owl:=<http://www.w3.org/2002/07/owl#>)
Ontology(
  TransitiveObjectProperty(:r)
  InverseObjectProperties(:r :ri)
  FunctionalObjectProperty(:f)
  HasKey(:K (:k) ())
  SubClassOf(:K ObjectAllValuesFrom(:r :FromK))
  SubClassOf(:K ObjectAllValuesFrom(:ri :FromKInv))
  SubClassOf(:P ObjectAllValuesFrom(:f :FuncFiller))
  SubClassOf(:P ObjectMaxCardinality(1 :f :FuncFiller))
  SubClassOf(:P ObjectSomeValuesFrom(:f :Q1))
  SubClassOf(:P ObjectSomeValuesFrom(:f :Q2))
  SubClassOf(:Q1 :FuncFiller)
  SubClassOf(:Q2 :FuncFiller)
  SubClassOf(ObjectIntersectionOf(:Q1 :Q2) :MergedQ)
  ClassAssertion(:K :i1)
  ClassAssertion(:K :i2)
  ObjectPropertyAssertion(:k :i1 :v)
  ObjectPropertyAssertion(:k :i2 :v)
  ObjectPropertyAssertion(:r :i1 :j)
  ClassAssertion(:P :i1)
  SubClassOf(:JTag ObjectAllValuesFrom(owl:topObjectProperty :GlobalHit))
  ClassAssertion(:JTag :j)
  SubClassOf(:NomSrc ObjectHasValue(:r :j))
  SubClassOf(:NomSrc ObjectAllValuesFrom(:r :NomFiller))
)",
            ),
            (
                "impure_universals_and_shared_unfolded_node",
                "Prefix(:=<http://ex.org/hb3#>)
Ontology(
  TransitiveObjectProperty(:t)
  InverseObjectProperties(:t :ti)
  SubClassOf(:A ObjectAllValuesFrom(:t :B))
  SubClassOf(:X ObjectAllValuesFrom(:t :B))
  SubClassOf(:B :BOut)
  SubClassOf(:E ObjectAllValuesFrom(:u :D))
  SubClassOf(:A ObjectSomeValuesFrom(:t :Y))
  SubClassOf(:Y ObjectSomeValuesFrom(:t :Z))
  SubClassOf(:E ObjectSomeValuesFrom(:u :W))
  SubClassOf(ObjectSomeValuesFrom(:ti :BOut) :TiHit)
)",
            ),
        ];

        for &(name, ofn) in fixtures {
            let axioms = ofn_read::parse(ofn).unwrap().axioms;
            let kinds: Vec<&AxiomKind> = axioms.iter().map(|a| &a.kind).collect();
            for &defer_mode in &[DeferStates::Never, DeferStates::Always] {
                for &threads in &[1usize, 4] {
                    let limits = Limits {
                        threads,
                        ..Limits::default()
                    };
                    let mut legacy_sat = Saturation::new();
                    let legacy_out = with_holder_blocks(false, || {
                        with_defer_states(defer_mode, || legacy_sat.classify(&kinds, None, &limits))
                    })
                    .unwrap();

                    let mut blocks_sat = Saturation::new();
                    let blocks_out = with_holder_blocks(true, || {
                        with_defer_states(defer_mode, || blocks_sat.classify(&kinds, None, &limits))
                    })
                    .unwrap();

                    assert_eq!(
                        blocks_out.taxonomy.axioms(),
                        legacy_out.taxonomy.axioms(),
                        "taxonomy mismatch on {name} (defer={defer_mode:?}, threads={threads})"
                    );
                    assert_eq!(
                        blocks_out.consistency, legacy_out.consistency,
                        "consistency mismatch on {name} (defer={defer_mode:?}, threads={threads})"
                    );
                    assert_eq!(
                        blocks_out.stats.tier, legacy_out.stats.tier,
                        "tier mismatch on {name}"
                    );
                    for cls in blocks_out.taxonomy.classes() {
                        assert_eq!(
                            blocks_sat.describe(cls).map(|d| d.instances),
                            legacy_sat.describe(cls).map(|d| d.instances),
                            "instances mismatch for {cls:?} on {name} (defer={defer_mode:?}, threads={threads})"
                        );
                    }
                    let _ = Class::thing();

                    // Shadow-set equality on every named class & individual context:
                    // decoded `alls` and `props` sets from Holder Blocks must match the
                    // legacy `alls` and `props` sets identically (eager mode, single-thread
                    // deterministic state, and deferred mode).
                    let b_ix = blocks_sat.index.as_ref().expect("blocks index");
                    let l_ix = legacy_sat.index.as_ref().expect("legacy index");
                    let b_hi = b_ix.horn.as_ref().expect("blocks horn index");
                    assert!(
                        !b_hi.blocks.is_empty(),
                        "expected non-empty HolderBlocks on {name}"
                    );
                    // Compare decoded R3 (`alls`) and R4 (`props`) sets across every named
                    // class and individual context by canonical `(role, filler)` node identity,
                    // including fresh fillers.
                    fn role_name(sat: &Saturation, r: Role) -> String {
                        sat.interner
                            .roles
                            .get(r as usize)
                            .map(|p| format!("{p:?}"))
                            .unwrap_or_else(|| format!("r#{r}"))
                    }
                    fn decode_node(sat: &Saturation, e: Ex) -> String {
                        match sat.interner.nodes[e as usize] {
                            Node::Class(id) => {
                                format!("C:{}", sat.interner.classes[id as usize].as_str())
                            }
                            Node::Nominal(id) => {
                                format!("I:{}", sat.interner.individuals[id as usize].as_str())
                            }
                            Node::Bottom => "BOT".to_string(),
                            Node::Top => "TOP".to_string(),
                            Node::Fresh(id) => format!("F:{id}"),
                            Node::Forall(r, f) => {
                                format!("ALL({},{})", role_name(sat, r), decode_node(sat, f))
                            }
                            Node::Exist(r, f) => {
                                format!("EX({},{})", role_name(sat, r), decode_node(sat, f))
                            }
                            Node::Conj(a, b) => {
                                format!("AND({},{})", decode_node(sat, a), decode_node(sat, b))
                            }
                            Node::AtMost1(r, f) => {
                                format!("LE1({},{})", role_name(sat, r), decode_node(sat, f))
                            }
                            Node::SelfLoop(r) => format!("SELF({})", role_name(sat, r)),
                            other => format!("OTHER({other:?})"),
                        }
                    }
                    let class_ex = |sat: &Saturation, cls: &Class| -> Option<Ex> {
                        sat.interner.nodes.iter().enumerate().find_map(|(e, n)| {
                            if let Node::Class(id) = *n
                                && &sat.interner.classes[id as usize] == cls
                            {
                                Some(e as Ex)
                            } else {
                                None
                            }
                        })
                    };
                    let nominal_ex =
                        |sat: &Saturation, ind: &crate::model::NamedIndividual| -> Option<Ex> {
                            sat.interner.nodes.iter().enumerate().find_map(|(e, n)| {
                                if let Node::Nominal(id) = *n
                                    && &sat.interner.individuals[id as usize] == ind
                                {
                                    Some(e as Ex)
                                } else {
                                    None
                                }
                            })
                        };
                    let mut targets: Vec<(String, Ex, Ex)> = Vec::new();
                    for cls in blocks_out.taxonomy.classes() {
                        if let (Some(b_ex), Some(l_ex)) =
                            (class_ex(&blocks_sat, cls), class_ex(&legacy_sat, cls))
                        {
                            targets.push((format!("class {cls:?}"), b_ex, l_ex));
                        }
                    }
                    let mut checked_individuals = 0usize;
                    for ind in blocks_sat.interner.individuals.iter() {
                        if let (Some(b_ex), Some(l_ex)) =
                            (nominal_ex(&blocks_sat, ind), nominal_ex(&legacy_sat, ind))
                        {
                            checked_individuals += 1;
                            targets.push((format!("individual {ind:?}"), b_ex, l_ex));
                        }
                    }
                    if name == "nominals_haskey_atmost_universal_role" {
                        assert!(
                            checked_individuals >= 4,
                            "expected >= 4 individual contexts on {name}, got {checked_individuals}"
                        );
                    }
                    let mut saw_fresh_filler = false;
                    for (label, b_ex, l_ex) in targets {
                        let (Some(bc), Some(lc)) = (
                            blocks_sat.ctx.get(b_ex as usize).and_then(|c| c.get()),
                            legacy_sat.ctx.get(l_ex as usize).and_then(|c| c.get()),
                        ) else {
                            continue;
                        };
                        let bst = bc.st.lock();
                        let lst = lc.st.lock();
                        if !bst.init || !lst.init || bst.bottom || lst.bottom {
                            assert_eq!(bst.bottom, lst.bottom, "bottom mismatch on {name} {label}");
                            continue;
                        }
                        let mut b_alls: BTreeSet<(String, String)> = BTreeSet::new();
                        let mut b_props: BTreeSet<(String, String)> = BTreeSet::new();
                        for &(s, x) in &bst.props {
                            let fnm = decode_node(&blocks_sat, x);
                            if fnm.starts_with("F:") {
                                saw_fresh_filler = true;
                            }
                            b_props.insert((role_name(&blocks_sat, s), fnm));
                        }
                        if let Some(x) = &bst.extra {
                            for &(s, a) in &x.horn.alls {
                                let fnm = decode_node(&blocks_sat, a);
                                if fnm.starts_with("F:") {
                                    saw_fresh_filler = true;
                                }
                                b_alls.insert((role_name(&blocks_sat, s), fnm));
                            }
                            for &hd in &x.horn.holders {
                                for &(s, a) in b_hi.blocks.r3_of(hd) {
                                    let fnm = decode_node(&blocks_sat, a);
                                    if fnm.starts_with("F:") {
                                        saw_fresh_filler = true;
                                    }
                                    b_alls.insert((role_name(&blocks_sat, s), fnm));
                                }
                                for &(s, a) in b_hi.blocks.r4_of(hd) {
                                    let fnm = decode_node(&blocks_sat, a);
                                    if fnm.starts_with("F:") {
                                        saw_fresh_filler = true;
                                    }
                                    b_props.insert((role_name(&blocks_sat, s), fnm));
                                }
                            }
                        }
                        let mut l_alls: BTreeSet<(String, String)> = BTreeSet::new();
                        let mut l_props: BTreeSet<(String, String)> = BTreeSet::new();
                        for &(s, x) in &lst.props {
                            let fnm = decode_node(&legacy_sat, x);
                            l_props.insert((role_name(&legacy_sat, s), fnm));
                        }
                        if let Some(x) = &lst.extra {
                            for &(s, a) in &x.horn.alls {
                                let fnm = decode_node(&legacy_sat, a);
                                l_alls.insert((role_name(&legacy_sat, s), fnm));
                            }
                        }
                        let _ = l_ix;
                        assert_eq!(
                            b_alls, l_alls,
                            "decoded R3 alls mismatch for {label} on {name} (defer={defer_mode:?}, threads={threads})"
                        );
                        assert_eq!(
                            b_props, l_props,
                            "decoded R4 props mismatch for {label} on {name} (defer={defer_mode:?}, threads={threads})"
                        );
                    }
                    if name == "chains_inverses_symmetric_absorbed" {
                        assert!(
                            saw_fresh_filler,
                            "expected fresh automaton fillers to be compared on {name}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn made_universal_on_universal_role_is_global_on_first_and_second_build() {
        use super::super::horn::with_holder_blocks;
        use super::super::{Limits, Saturation};
        use crate::model::{AxiomKind, Class, NamedIndividual};
        use crate::ofn_read;

        // Fable Q1 edge case: a role chain containing `owl:topObjectProperty` creates an
        // automaton transition labeled with the universal role. The made universal must be
        // marked GLOBAL and registered in `ix.universal` on BOTH the first build and any
        // subsequent build over the same interner, and must NOT enter `HolderBlocks`.
        let ofn = "Prefix(:=<http://ex.org/urole#>)
Prefix(owl:=<http://www.w3.org/2002/07/owl#>)
Ontology(
  SubObjectPropertyOf(ObjectPropertyChain(:r owl:topObjectProperty) :s)
  SubClassOf(:A ObjectAllValuesFrom(:s :B))
  ClassAssertion(:A :a)
  ObjectPropertyAssertion(:r :a :x)
  ClassAssertion(:C :c)
)";
        let axioms = ofn_read::parse(ofn).unwrap().axioms;
        let kinds: Vec<&AxiomKind> = axioms.iter().map(|a| &a.kind).collect();
        let limits = Limits {
            threads: 1,
            ..Limits::default()
        };
        let b_cls = Class::new("http://ex.org/urole#B");
        let c_ind = NamedIndividual::new("http://ex.org/urole#c");

        for &hb in &[false, true] {
            let mut sat = Saturation::new();
            let out1 = with_holder_blocks(hb, || sat.classify(&kinds, None, &limits)).unwrap();
            let inst1 = sat.describe(&b_cls).unwrap().instances;
            assert!(
                inst1.contains(&c_ind),
                "first build (holder_blocks={hb}) must entail :B(:c) via universal-role transition; got {inst1:?}"
            );
            // Verify every Forall over a universal role is marked GLOBAL and absent from HolderBlocks.
            let ix1 = sat.index.as_ref().unwrap();
            let hi1 = ix1.horn.as_ref().unwrap();
            let mut saw_univ_forall1 = false;
            for e in 0..hi1.base {
                if let Node::Forall(r, _) = ix1.head(e).node
                    && ix1.is_universal(r)
                {
                    saw_univ_forall1 = true;
                    assert!(
                        hi1.is(e, HornIx::GLOBAL),
                        "universal-role Forall {e} must be marked GLOBAL on first build"
                    );
                }
            }
            assert!(
                saw_univ_forall1,
                "expected at least one universal-role Forall on first build"
            );
            for &(s, _) in &hi1.blocks.all {
                assert!(
                    !ix1.is_universal(s),
                    "HolderBlocks must never contain a universal-role transition"
                );
            }
            // Real incremental second build over the SAME interner (passing `Some(changed)`
            // instead of `None`, which would reset the interner) must preserve GLOBAL flags
            // and entailment.
            let extra =
                ofn_read::parse("Prefix(:=<http://ex.org/urole#>)\nOntology( SubClassOf(:D :E) )")
                    .unwrap()
                    .axioms;
            let mut kinds2 = kinds.clone();
            kinds2.push(&extra[0].kind);
            let added = [&extra[0].kind];
            let changed = super::super::Changes {
                added: &added,
                removed: &[],
            };
            let nodes_before = sat.interner.nodes.len();
            let out2 =
                with_holder_blocks(hb, || sat.classify(&kinds2, Some(changed), &limits)).unwrap();
            assert!(
                sat.interner.nodes.len() > nodes_before,
                "incremental second build must reuse and extend the existing interner"
            );
            let ix2 = sat.index.as_ref().unwrap();
            let hi2 = ix2.horn.as_ref().unwrap();
            let mut saw_univ_forall2 = false;
            for e in 0..hi2.base {
                if let Node::Forall(r, _) = ix2.head(e).node
                    && ix2.is_universal(r)
                {
                    saw_univ_forall2 = true;
                    assert!(
                        hi2.is(e, HornIx::GLOBAL),
                        "universal-role Forall {e} must be marked GLOBAL on incremental second build"
                    );
                }
            }
            assert!(
                saw_univ_forall2,
                "expected at least one universal-role Forall on incremental second build"
            );
            for &(s, _) in &hi2.blocks.all {
                assert!(
                    !ix2.is_universal(s),
                    "HolderBlocks must never contain a universal-role transition on second build"
                );
            }
            let inst2 = sat.describe(&b_cls).unwrap().instances;
            assert!(
                inst2.contains(&c_ind),
                "incremental second build (holder_blocks={hb}) must entail :B(:c); got {inst2:?}"
            );
            assert_eq!(out1.consistency, out2.consistency);
        }
    }

    #[test]
    fn holder_block_preadmits_holder_log_growth_and_advances_flushed_holders() {
        use super::super::horn::HolderBlocks;
        use super::super::index::{Axioms, Index, Interner, Node};

        let mut it = Interner::new();
        let c0 = it.class(&crate::model::Class::new("http://ex.org/hblog#C0"));
        let c1 = it.class(&crate::model::Class::new("http://ex.org/hblog#C1"));
        let nom = it.nominal(&crate::model::NamedIndividual::new("http://ex.org/hblog#n"));
        let r = it.role(super::super::index::RoleName::Object(
            crate::model::ObjectProperty::new("http://ex.org/hblog#r"),
        ));
        let mut ix = Index::build(&Axioms::default(), &mut it, None, &|| false).unwrap();
        let n = it.nodes.len();
        let mut block_id = vec![0u32; n];
        block_id[c0 as usize] = 1;
        let blocks = HolderBlocks {
            block_id,
            all_at: vec![0, 1],
            all: vec![(r, c1)],
            r3_len: vec![1],
            r3_roles_at: vec![0, 1],
            r3_roles_len: vec![1],
            r3_roles: vec![r],
            r4_at: vec![0, 0],
            r4: Vec::new(),
        };
        ix.horn = Some(Box::new(HornIx {
            flags: vec![0; n],
            base: n as Ex,
            dominate: false,
            recursive_existentials: false,
            share_successors: false,
            dead: Vec::new(),
            uncounted: Vec::new(),
            top_atmost: Vec::new(),
            body_exist: Vec::new(),
            blocks,
            defer: None,
        }));
        let hi = ix.horn.as_deref().unwrap();

        // 1. Refused pre-admission must not grow `h.holders` or push the holder.
        struct RefuseAdmit;
        impl Sink for RefuseAdmit {
            fn me(&mut self, _: Concl) {}
            fn send(&mut self, _: Ex, _: Concl) {}
            fn reserve_data(&mut self, _: usize) -> bool {
                false
            }
        }
        let mut st_refuse = State::default();
        holder_block(&ix, hi, &mut st_refuse, c0, &mut RefuseAdmit);
        assert!(
            st_refuse
                .extra
                .as_ref()
                .is_none_or(|x| x.horn.holders.is_empty() && x.horn.holders.capacity() == 0),
            "refused pre-admission must leave holders empty and unallocated"
        );

        // 2. Successful pre-admission pushes `c0`, marks dirty for nominal successor, and
        //    a non-interrupted flush sends `c1` to `nom` and advances `flushed_holders`.
        struct RecordAdmit {
            sent: Vec<(Ex, Concl)>,
            admitted: usize,
            released: usize,
        }
        impl Sink for RecordAdmit {
            fn me(&mut self, _: Concl) {}
            fn send(&mut self, to: Ex, c: Concl) {
                self.sent.push((to, c));
            }
            fn reserve_data(&mut self, bytes: usize) -> bool {
                self.admitted += bytes;
                true
            }
            fn release_data(&mut self, bytes: usize) {
                self.released += bytes;
            }
            fn core(&self, _ix: &Index, e: Ex, out: &mut Vec<Ex>) {
                out.clear();
                out.push(e);
            }
        }
        let mut st = State {
            real: true,
            ..State::default()
        };
        hs(&mut st).succ.insert((r, nom));
        let mut out = RecordAdmit {
            sent: Vec::new(),
            admitted: 0,
            released: 0,
        };
        holder_block(&ix, hi, &mut st, c0, &mut out);
        assert!(out.admitted >= 4 * std::mem::size_of::<Ex>());
        assert_eq!(hs(&mut st).holders, vec![c0]);
        assert!(hs(&mut st).dirty);
        let did_send = flush(&ix, c0, &mut st, &mut out);
        assert!(did_send);
        assert!(out.sent.contains(&(nom, Concl::Sub(c1))));
        assert_eq!(hs(&mut st).flushed_holders, 1);
        assert_eq!(hs(&mut st).flushed_succ, 1);
        let _ = Node::Top;
    }

    #[test]
    fn holder_block_preadmits_all_roles_and_refuses_tight_cap_on_wide_role_expansion() {
        use super::super::horn::{HolderBlocks, with_holder_blocks};
        use super::super::index::{Axioms, Index, Interner};
        use super::super::{Error, Limits, Saturation};
        use crate::model::AxiomKind;
        use crate::ofn_read;
        use std::fmt::Write;

        // 1. Unit check: `holder_block` pre-admits `h.all_roles` growth before allocating
        //    and polls `go_on()` every 32 items in the membership scan.
        let mut it = Interner::new();
        let h_node = it.class(&crate::model::Class::new("http://ex.org/wide#H"));
        let filler = it.class(&crate::model::Class::new("http://ex.org/wide#F"));
        let n_roles = 128usize;
        let roles: Vec<Role> = (0..n_roles)
            .map(|k| {
                it.role(super::super::index::RoleName::Object(
                    crate::model::ObjectProperty::new(format!("http://ex.org/wide#r{k}")),
                ))
            })
            .collect();
        let mut ix = Index::build(&Axioms::default(), &mut it, None, &|| false).unwrap();
        let n = it.nodes.len();
        let mut block_id = vec![0u32; n];
        block_id[h_node as usize] = 1;
        let all: Vec<(Role, Ex)> = roles.iter().map(|&r| (r, filler)).collect();
        let blocks = HolderBlocks {
            block_id,
            all_at: vec![0, n_roles as u32],
            all,
            r3_len: vec![n_roles as u32],
            r3_roles_at: vec![0, n_roles as u32],
            r3_roles_len: vec![n_roles as u32],
            r3_roles: roles.clone(),
            r4_at: vec![0, 0],
            r4: Vec::new(),
        };
        ix.horn = Some(Box::new(HornIx {
            flags: vec![0; n],
            base: n as Ex,
            dominate: false,
            recursive_existentials: false,
            share_successors: false,
            dead: Vec::new(),
            uncounted: Vec::new(),
            top_atmost: Vec::new(),
            body_exist: Vec::new(),
            blocks,
            defer: None,
        }));
        let hi = ix.horn.as_deref().unwrap();

        struct CappedSink {
            cap: usize,
            live: usize,
            peak: usize,
            refused: bool,
            polls: usize,
            cancel_on_poll: usize,
        }
        impl Sink for CappedSink {
            fn me(&mut self, _: Concl) {}
            fn send(&mut self, _: Ex, _: Concl) {}
            fn go_on(&self) -> bool {
                true
            }
            fn reserve_data(&mut self, bytes: usize) -> bool {
                if self.live.saturating_add(bytes) > self.cap {
                    self.refused = true;
                    return false;
                }
                self.live += bytes;
                self.peak = self.peak.max(self.live);
                true
            }
            fn keep_data(&mut self, bytes: usize) {
                self.live += bytes;
                self.peak = self.peak.max(self.live);
            }
            fn release_data(&mut self, bytes: usize) {
                self.live = self.live.saturating_sub(bytes);
            }
        }

        // Allow `Extra` + `holders` (4*4=16) + up to 16 roles (`all_roles` cap 16 = 64 bytes),
        // refusing the next growth (16 -> 32, peak = 48 * 4 = 192 bytes).
        let cap = std::mem::size_of::<super::super::saturate::Extra>() + 16 + 128;
        let mut st = State::default();
        let mut sink = CappedSink {
            cap,
            live: 0,
            peak: 0,
            refused: false,
            polls: 0,
            cancel_on_poll: usize::MAX,
        };
        holder_block(&ix, hi, &mut st, h_node, &mut sink);
        assert!(
            sink.refused,
            "tight cap must refuse wide all_roles expansion"
        );
        assert!(
            sink.peak <= cap,
            "admitted peak {} must never exceed cap {cap}",
            sink.peak
        );
        let h_st = &st.extra.as_ref().unwrap().horn;
        assert!(
            h_st.all_roles.capacity() * std::mem::size_of::<Role>() <= cap,
            "actual all_roles allocation {} must stay below cap {cap}",
            h_st.all_roles.capacity() * std::mem::size_of::<Role>()
        );
        assert!(
            h_st.all_roles.len() < n_roles,
            "refused expansion must stop early before pushing all {n_roles} roles"
        );

        // Verify cancellation polling every 32 items inside the membership scan when
        // `h.all_roles` already contains many roles.
        struct CancelAfterPoll {
            polls: std::cell::Cell<usize>,
            limit: usize,
        }
        impl Sink for CancelAfterPoll {
            fn me(&mut self, _: Concl) {}
            fn send(&mut self, _: Ex, _: Concl) {}
            fn go_on(&self) -> bool {
                let n = self.polls.get() + 1;
                self.polls.set(n);
                n < self.limit
            }
        }
        let mut st_cancel = State::default();
        hs(&mut st_cancel).all_roles = (10_000..10_100 as Role).collect();
        let mut cancel_sink = CancelAfterPoll {
            polls: std::cell::Cell::new(0),
            limit: 1,
        };
        holder_block(&ix, hi, &mut st_cancel, h_node, &mut cancel_sink);
        assert_eq!(
            cancel_sink.polls.get(),
            1,
            "membership scan must poll and stop on the very first 32-step boundary"
        );
        assert_eq!(
            hs(&mut st_cancel).all_roles.len(),
            100,
            "cancelled membership scan must not push past the first 32-step poll"
        );
        let _ = sink.polls;
        let _ = sink.cancel_on_poll;

        // 2. End-to-end check: 1,500 subclasses inheriting a holder with 2,000 non-absorbed
        //    pure-universal roles under a 5 MB cap must refuse the Horn run before exceeding
        //    the budget (previously bypassed admission and allocated ~16.1 MiB unmetered).
        let mut ofn = String::from(
            "Prefix(:=<http://ex.org/widecap#>)\nOntology(\n  DisjointClasses(:F :X)\n",
        );
        for j in 0..2_000 {
            writeln!(ofn, "  SubClassOf(:H ObjectAllValuesFrom(:r{j} :F))").unwrap();
        }
        for i in 0..1_500 {
            writeln!(ofn, "  SubClassOf(:C{i} :H)").unwrap();
        }
        ofn.push(')');
        let axioms = ofn_read::parse(&ofn).unwrap().axioms;
        let kinds: Vec<&AxiomKind> = axioms.iter().map(|a| &a.kind).collect();
        let cap_bytes = 5 * 1024 * 1024;
        let charged = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let charged_cb = std::sync::Arc::clone(&charged);
        let limits = Limits {
            threads: 1,
            max_memory: Some(cap_bytes),
            charge: Some(std::sync::Arc::new(move |more| {
                let mut cur = charged_cb.load(std::sync::atomic::Ordering::Relaxed);
                loop {
                    let next = cur.saturating_add(more);
                    if next > cap_bytes {
                        return false;
                    }
                    match charged_cb.compare_exchange_weak(
                        cur,
                        next,
                        std::sync::atomic::Ordering::SeqCst,
                        std::sync::atomic::Ordering::Relaxed,
                    ) {
                        Ok(_) => return true,
                        Err(actual) => cur = actual,
                    }
                }
            })),
            ..Limits::default()
        };
        let mut sat = Saturation::new();
        let out = with_holder_blocks(true, || sat.classify(&kinds, None, &limits)).unwrap();
        assert!(
            out.stats.horn_over_budget,
            "5 MB cap must refuse wide Horn role expansion (got horn_over_budget=false, peak={})",
            out.stats.peak_memory
        );
        assert_eq!(
            out.stats.outside_el.taken, 0,
            "refused Horn run must fall back to EL with zero Horn axioms taken"
        );
        assert!(
            !out.complete,
            "fallback after Horn memory refusal must report incomplete"
        );
        let total_charged = charged.load(std::sync::atomic::Ordering::SeqCst);
        assert!(
            total_charged <= cap_bytes,
            "pooled charge {total_charged} must never exceed cap {cap_bytes}"
        );
        assert!(
            out.stats.peak_memory <= cap_bytes + 512 * 1024,
            "attempted peak {} must stay tightly bounded near 5 MB cap {cap_bytes}",
            out.stats.peak_memory
        );
        let strict_limits = Limits {
            strict: true,
            charge: None,
            ..limits
        };
        let mut strict_sat = Saturation::new();
        let strict_res =
            with_holder_blocks(true, || strict_sat.classify(&kinds, None, &strict_limits));
        assert!(
            matches!(strict_res, Err(Error::Memory { .. } | Error::Incomplete(_))),
            "strict mode must reject wide role expansion under 5 MB cap, got {strict_res:?}"
        );
    }

    #[test]
    fn flush_r3_polls_cancellation_every_32_entries_inside_matching_run() {
        use super::super::horn::HolderBlocks;
        use super::super::index::{Axioms, Index, Interner};

        let mut it = Interner::new();
        let h_node = it.class(&crate::model::Class::new("http://ex.org/r3poll#H"));
        let succ_c = it.class(&crate::model::Class::new("http://ex.org/r3poll#Succ"));
        let r = it.role(super::super::index::RoleName::Object(
            crate::model::ObjectProperty::new("http://ex.org/r3poll#r"),
        ));
        let fillers: Vec<Ex> = (0..100)
            .map(|k| {
                it.class(&crate::model::Class::new(format!(
                    "http://ex.org/r3poll#F{k}"
                )))
            })
            .collect();
        let mut ix = Index::build(&Axioms::default(), &mut it, None, &|| false).unwrap();
        let n = it.nodes.len();
        let mut block_id = vec![0u32; n];
        block_id[h_node as usize] = 1;
        let all: Vec<(Role, Ex)> = fillers.iter().map(|&f| (r, f)).collect();
        let blocks = HolderBlocks {
            block_id,
            all_at: vec![0, all.len() as u32],
            all,
            r3_len: vec![fillers.len() as u32],
            r3_roles_at: vec![0, 1],
            r3_roles_len: vec![1],
            r3_roles: vec![r],
            r4_at: vec![0, 0],
            r4: Vec::new(),
        };
        ix.horn = Some(Box::new(HornIx {
            flags: vec![0; n],
            base: n as Ex,
            dominate: false,
            recursive_existentials: false,
            share_successors: false,
            dead: Vec::new(),
            uncounted: Vec::new(),
            top_atmost: Vec::new(),
            body_exist: Vec::new(),
            blocks,
            defer: None,
        }));

        struct PollCounterSink {
            polls: std::cell::Cell<usize>,
            cancel_on: usize,
        }
        impl Sink for PollCounterSink {
            fn me(&mut self, _: Concl) {}
            fn send(&mut self, _: Ex, _: Concl) {}
            fn go_on(&self) -> bool {
                let n = self.polls.get() + 1;
                self.polls.set(n);
                n < self.cancel_on
            }
            fn core(&self, _ix: &Index, e: Ex, out: &mut Vec<Ex>) {
                out.clear();
                out.push(e);
            }
        }

        // Check both the single-role fast path and the binary search in a
        // mixed block. The matching run is long enough to poll twice.
        for mixed in [false, true] {
            let mut st = State::default();
            hs(&mut st).holders.push(h_node);
            hs(&mut st).all_roles.push(r);
            hs(&mut st).succ.insert((r, succ_c));
            hs(&mut st).dirty = true;

            if mixed {
                let blocks = &mut ix.horn.as_mut().unwrap().blocks;
                blocks.all.last_mut().unwrap().0 = r + 1;
                blocks.r3_roles.push(r + 1);
                blocks.r3_roles_len[0] = 2;
                hs(&mut st).all_roles.push(r + 1);
            }
            let mut sink = PollCounterSink {
                polls: std::cell::Cell::new(0),
                cancel_on: 2,
            };
            let sent = flush(&ix, h_node, &mut st, &mut sink);
            assert!(
                !sent,
                "flush must abort and return false when cancelled inside matching R3 run"
            );
            assert_eq!(
                sink.polls.get(),
                2,
                "expected cancellation on poll #2 inside matching R3 run"
            );
        }
    }
}
