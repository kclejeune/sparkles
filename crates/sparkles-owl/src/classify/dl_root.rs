//! The root context of a rooted run of roadmap item 603's Tier D (F24, "Nominals in the
//! disjunctive rules"): the context with the empty core, whose clauses hold no x, where the
//! facts about named individuals meet. It follows the general rooted calculus of Tena
//! Cucala, Cuenca Grau and Horrocks (*Pay-As-You-Go Consequence-Based Reasoning for the
//! Description Logic SROIQ*, AIJ 2021, Tables 2 and 3).
//!
//! The root starts with `⊤ → N_u(u)` for the singleton class `N_u` of every constant u, so
//! that every named individual exists, and with what the ontology's clauses with the body
//! `owl:Thing` give each constant. Its Hyper rule binds the ontology clause's x to a
//! constant, so that a premise is a root clause whose maximal literal is a ground atom
//! `B(u)`. The ontology clauses are those of the EL index, read as the rules of
//! [`super::dl_rules`] read them over x (told subsumers, conjunctions, existential
//! restrictions, disjointness and universal restrictions), Tier D's clauses with two or
//! more disjuncts, and `N_v(x) → x ≈ v` of each singleton class. An existential restriction
//! e gives `r(u, f_e(u))` and the atom of its successor's core over `f_e(u)`, and a
//! universal restriction meets the role atoms over `f_e(u)` in the root. The empty clause
//! makes the root unsatisfiable, which makes the ontology inconsistent.
//!
//! The equality rules are those of [`super::dl_eq`], which rewrite a constant everywhere in
//! a root literal. Join resolves a maximal ground atom or equality of constants with the
//! same literal in another clause's body, in the root and in every other context.
//!
//! Every context reasons about its own ground literals (F24, item 804's first departure).
//! Hyper binds the ontology clause's x to a constant in every context, so that a premise is
//! any clause whose maximal literal is a ground atom `B(u)`, and a role atom with a constant
//! at an end meets the universal restrictions of the constant's holders in the context that
//! holds it. Each context keeps its processed clauses by the constants of their maximal
//! literals for these rules, as the root does. The root holds the unconditional facts, and
//! its processed clauses with an empty body go to the contexts registered for one of
//! their constants, whether the registration or the clause comes first. A context
//! registers with the root for the constants of every maximal literal of its processed
//! clauses, inside `f_e(u)` included, and for those of the ground literals in its bodies.
//! The run uses no markers in the root, no r-Succ and no r-Pred of a root clause with a
//! body. A conditional ground clause of a context, such as `⊤ → B(u) ∨ C(x)`, has its
//! consequences at u derived in that context from the actual disjunction, where the
//! journal's root derives them under every combination of markers.
//!
//! A maximal literal over `f_e(u)` in any context takes Succ: the context registers with e's
//! hypothetical successor, which has the empty core, records the constant u for the edge and
//! sends the successor the markers of the atoms over `f_e(u)`. The edge is identified by the
//! context, the restriction and the constant, and is distinct from the context's edge for
//! `f_e(x)`. The successor's clauses over its predecessor come back with y read as u and x as
//! `f_e(u)` (Pred), for every constant the context reached it by, and a role atom between x
//! and a constant comes back too, as Table 3 admits for the root. Every context sends each
//! of its successors the markers of its maximal ground atoms and equalities of constants,
//! so that one edge covers every successor trigger of Definition 4 (the journal's K2).
//!
//! With counting, a holder at an individual uses the same at-most clause as a holder at
//! x. Its role premises carry the conditions under which the neighbours exist and belong
//! to the qualifier. The conclusion stays in their context, where Eq and Pred already
//! read equalities over constants and their successor terms.

mod body_eq;
pub(super) mod count;

use super::dl_clause::{
    Clause, Lit, Made, RTerm, Rooted, XL, XLit, admit_lit, hash_table_bytes, hash_table_grow_bound,
    map_vec_bytes, map_vec_bytes_poll, map_vec_push_bound, map_vec_push_dedup, next_vec_cap,
    set_insert_bound, set_insert_delta, terms_of, vec_grow_bound, vec_push_delta,
};
use super::dl_rules::{
    Bill, DlIx, DlSt, Found, MREPAIR_CF, MREPAIR_HOLDER, MREPAIR_NO_REPLAY, MREPAIR_NO_RETURN,
    MREPAIR_ON, MREPAIR_UNITS, MREPAIR_WIDE, Meter, PRUNE_SCRATCH_ELEM, RECORD_SLACK, RootDerive,
    Side, WORK_READS, dix, dl, drain, drain_admitted, drain_with_admitted, ds, ds_admit,
    for_each_all, mark_interrupted, merge_parts, no_xy, pred_id, restricted, side,
    side_exact_bytes, side_parts_bytes, unit,
};
use super::index::{BOTTOM, Ex, Index, Node, Role, TOP};
use super::saturate::{Concl, CreditGuard, DlGuard, Guard, Sink, State};
use rustc_hash::{FxHashMap, FxHashSet};

/// What a context of a rooted run keeps for the rules at the constants and over `f_e(u)`.
/// Every context keeps its processed clauses by constant and its edges over `f_e(u)`. The
/// root keeps the contexts registered with it and the facts it sends them, and another
/// context keeps the root's facts it received and the constants it registered for.
#[derive(Default, Clone)]
pub struct RootSt {
    /// Processed clauses with a maximal ground holder of a universal, by constant.
    by_const: FxHashMap<u32, Vec<(u32, Lit)>>,
    /// the processed clauses with a maximal role atom that has the constant u at an end,
    /// by u
    roles_of: FxHashMap<u32, Vec<u32>>,
    /// Maximal role pivots from x to a constant, by oriented role.
    local_roles: FxHashMap<Role, Vec<(u32, Lit)>>,
    /// in the root, the contexts registered for each constant
    edges: FxHashMap<u32, Vec<Ex>>,
    /// in the root, the same registrations as pairs of context and constant
    edge_set: FxHashSet<(Ex, u32)>,
    /// root facts and conditional constant equality markers, by each head constant
    ready: FxHashMap<u32, Vec<u32>>,
    /// in another context, the root's clauses it received, by table id
    seen: FxHashSet<u32>,
    /// in another context, the constants it registered with the root for
    edged: FxHashSet<u32>,
    /// the context's maximal ground atoms and equalities of constants, in the order found,
    /// which its successors take as markers
    ground: Vec<u32>,
    /// The position of each XL id in `ground`.
    ground_positions: FxHashMap<u32, u32>,
    /// The last position of the contiguous prefix sent to each destination.
    ground_sent_through: FxHashMap<Ex, u32>,
    /// Sends outside that prefix, including repair sends for literals absent from `ground`.
    ground_sent_early: FxHashSet<(Ex, u32)>,
    /// in another context, the ground markers it holds
    gmarks: FxHashSet<u32>,
    /// the context's edges over `f_e(u)`, by existential restriction and constant
    succ_set: FxHashSet<(Ex, u32)>,
    /// the existential restrictions and constants of the context's edges over `f_e(u)` to
    /// each successor
    by_succ: FxHashMap<Ex, Vec<(Ex, u32)>>,
    /// cached constants-only successor clauses that arrived before any eligible edge and
    /// have not yet been delivered, by successor
    pub(super) pred_pending: FxHashMap<Ex, Vec<u32>>,
    /// in the root, auxiliary constants of the Nom rule whose `owl:Thing` consequences
    /// have already been seeded
    seeded_aux: FxHashSet<u32>,
}

/// What a context keeps for row 1231's marker repair (PLAN v3.1's rule M), in the run's
/// [`MTab`] and not in [`RootSt`], so that a run without the repair holds none of it
/// (item 1247).
#[derive(Default, Clone)]
pub(super) struct MRep {
    /// with row 1231's marker repair, in another context, the ground literals it told the
    /// root it holds (M-send)
    mheld: FxHashSet<Lit>,
    /// with the repair, in another context, the clauses the root returned to it, by table
    /// id, under each literal of their bodies (M-return)
    rets: FxHashMap<Lit, Vec<u32>>,
    /// with the repair, in the root, the contexts that hold each ground literal
    holders: FxHashMap<Lit, Vec<Ex>>,
    /// with the repair, in the root, the same holders as pairs of context and literal
    hold_set: FxHashSet<(Ex, Lit)>,
    /// with the repair, in the root, the held literals by id, under each of their constants
    held_at: FxHashMap<u32, Vec<u32>>,
    /// with the repair, in the root, its processed clauses whose bodies are ground
    /// triggers, under each body literal
    gbody: FxHashMap<Lit, Vec<u32>>,
    /// with the repair's pair set, whether the root reaches the context by successors,
    /// which the root is from its start
    reached: bool,
    /// with the repair's pair set, in the root, the contexts it reaches by successors that
    /// told it so, and the constants each context registered for
    reach_set: FxHashSet<Ex>,
    regs: FxHashMap<Ex, Vec<u32>>,
    /// with the repair's pair set, in a context the root reaches, the successors it told
    told: FxHashSet<Ex>,
    /// with the repair, in the root, the ids of its processed clauses with an empty body
    /// and one ground literal in the head, under that literal
    units: FxHashMap<Lit, Vec<u32>>,
}

/// The marker repair's state of a run's contexts (item 1247), in slots that the contexts
/// name by [`DlSt::mslot`](super::dl_rules::DlSt), one more than the slot's index, which
/// fits in the padding of [`DlSt`] so that a context holds no more for the repair than a
/// context of a run without it. A run makes the table with its first use, which only the
/// repair has, and charges it, each slot and each [`MRep`] to the memory budget. A handler
/// takes a context's state out of its slot ([`MHeld`]) for the reads and changes that call
/// nothing that reaches the context's rules again, and the state goes back when it is done.
#[derive(Default)]
pub struct MTab {
    slots: parking_lot::Mutex<Vec<Option<Box<MRep>>>>,
    /// A known root unit can defer notices until a root clause needs it for a return.
    /// A demand closes the entry without removing its key.
    deferred_units: parking_lot::Mutex<FxHashMap<Lit, Option<Vec<Ex>>>>,
    #[cfg(test)]
    _live: MTabLive,
}

/// A count, on each thread, of the tables made on it less the tables dropped on it, for the
/// test that checks that a worker that loses the race to install the table frees its own
/// before it gives its charge back. A run on several threads can make a table on one thread
/// and drop it on another, so a thread's count can be negative, and only its changes within
/// one thread mean anything. It holds no bytes.
#[cfg(test)]
pub(super) struct MTabLive;

#[cfg(test)]
thread_local! {
    static MTABS_LIVE: std::cell::Cell<isize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
impl Default for MTabLive {
    fn default() -> Self {
        MTABS_LIVE.with(|n| n.set(n.get() + 1));
        MTabLive
    }
}

#[cfg(test)]
impl Drop for MTabLive {
    fn drop(&mut self) {
        MTABS_LIVE.with(|n| n.set(n.get() - 1));
    }
}

/// [`MTabLive`]'s count on this thread, for tests.
#[cfg(test)]
pub(super) fn mtabs_live() -> isize {
    MTABS_LIVE.with(|n| n.get())
}

impl MTab {
    /// The bytes the table holds: itself with its shared count, its slots and the states in
    /// them, which the run charged as they grew. A state taken out of its slot is not
    /// counted, so the count is exact only when no handler holds one, as between the
    /// saturation and the partial-answer record and in the tests that recount the table.
    pub(super) fn bytes(&self) -> usize {
        let slots = self.slots.lock();
        let deferred = self.deferred_units.lock();
        MTAB_BYTES
            + slots.capacity() * std::mem::size_of::<Option<Box<MRep>>>()
            + slots.iter().flatten().map(|m| m.bytes()).sum::<usize>()
            + hash_table_bytes(
                deferred.capacity(),
                std::mem::size_of::<(Lit, Option<Vec<Ex>>)>(),
            )
            + deferred
                .values()
                .flatten()
                .map(|v| v.capacity() * std::mem::size_of::<Ex>())
                .sum::<usize>()
    }

    /// Publishes a processed root unit with no return demand yet. Only the root adds
    /// keys, so admitting its map growth outside the lock cannot race another insertion.
    fn open_unit<S: Sink>(&self, l: Lit, out: &mut S) -> bool {
        let entry = std::mem::size_of::<(Lit, Option<Vec<Ex>>)>();
        let bound = {
            let units = self.deferred_units.lock();
            if units.contains_key(&l) {
                return true;
            }
            hash_table_grow_bound(units.len(), units.capacity(), 1, entry)
        };
        let Some(bound) = bound else {
            out.speculative_overflow();
            return false;
        };
        if bound > 0 && !out.admit_dl(bound) {
            return false;
        }
        let delta = {
            let mut units = self.deferred_units.lock();
            let before = hash_table_bytes(units.capacity(), entry);
            units.insert(l, Some(Vec::new()));
            hash_table_bytes(units.capacity(), entry) - before
        };
        if bound > 0 {
            out.commit_dl(bound, delta);
        }
        true
    }

    /// Atomically defers a holder or reports that it must send the notice. Admission
    /// runs outside the lock. A demand that arrived during admission wins the race.
    fn defer_unit<S: Sink>(&self, l: Lit, holder: Ex, out: &mut S) -> Option<bool> {
        let mut guard = DlGuard::new(out);
        loop {
            let bound = {
                let mut units = self.deferred_units.lock();
                let Some(Some(holders)) = units.get_mut(&l) else {
                    return Some(false);
                };
                match vec_grow_bound(holders) {
                    Some(need) if need <= guard.bytes() => {
                        let delta = vec_push_delta(holders, holder);
                        drop(units);
                        guard.commit(delta);
                        return Some(true);
                    }
                    need => need,
                }
            };
            let Some(bound) = bound else {
                guard.speculative_overflow();
                return None;
            };
            if !guard.admit_add(bound - guard.bytes()) {
                return None;
            }
        }
    }
    /// The slots that hold a state, taken or not, for tests.
    #[cfg(test)]
    pub(super) fn len(&self) -> usize {
        self.slots.lock().len()
    }
    /// Whether some thread holds the table's lock, for tests that check that no admission
    /// runs under it.
    #[cfg(test)]
    pub(super) fn locked(&self) -> bool {
        self.slots.is_locked()
    }
}

/// The bytes of a run's [`MTab`] before its first slot: the table and the counts of its
/// shared pointer.
pub(super) const MTAB_BYTES: usize = std::mem::size_of::<MTab>() + 2 * std::mem::size_of::<usize>();

/// A context's repair state taken out of its slot of the run's [`MTab`], which goes back to
/// the slot when this is dropped, so that a return or an unwind keeps it. A slot is taken
/// once at a time: taking it again before it is back panics, which a handler that called
/// something that reaches its context's rules again while it held the state would do.
pub(super) struct MHeld {
    tab: std::sync::Arc<MTab>,
    slot: u32,
    m: Option<Box<MRep>>,
}

impl Drop for MHeld {
    fn drop(&mut self) {
        if let Some(m) = self.m.take() {
            self.tab.slots.lock()[self.slot as usize - 1] = Some(m);
        }
    }
}

impl std::ops::Deref for MHeld {
    type Target = MRep;
    fn deref(&self) -> &MRep {
        self.m.as_deref().expect("held until dropped")
    }
}

impl std::ops::DerefMut for MHeld {
    fn deref_mut(&mut self) -> &mut MRep {
        self.m.as_deref_mut().expect("held until dropped")
    }
}

/// Takes the context's repair state out of its slot, or `None` when the context has none.
pub(super) fn mrep_get<S: Sink>(x: &DlSt, out: &S) -> Option<MHeld> {
    if x.mslot == 0 {
        return None;
    }
    let tab = out
        .dl()
        .mtab
        .get()
        .expect("a context with a slot has its run's table")
        .clone();
    let m = tab.slots.lock()[x.mslot as usize - 1].take();
    assert!(
        m.is_some(),
        "a context's repair state is taken once at a time"
    );
    Some(MHeld {
        tab,
        slot: x.mslot,
        m,
    })
}

/// Reads the context's repair state in its slot, or `None` when the context has none. The
/// state must be in its slot: reading it while a handler holds it panics.
pub(super) fn mrep_peek<S: Sink, R>(x: &DlSt, out: &S, f: impl FnOnce(&MRep) -> R) -> Option<R> {
    if x.mslot == 0 {
        return None;
    }
    let tab = out.dl().mtab.get()?;
    let slots = tab.slots.lock();
    let m = slots[x.mslot as usize - 1].as_deref();
    Some(f(m.expect(
        "a context's repair state is read while it is in its slot",
    )))
}

/// Pre-admits and takes the context's repair state, made with its first use: the run's
/// table with the run's first, then the context's slot and state. `None` when admission
/// refused or a slot index would not fit, with no slot made and the context naming none.
/// The run's table stays once it is made and charged, so a refusal of the slot after the
/// table was admitted leaves the table installed with no slot for this context, and the
/// run's ledger still holds exactly its bytes.
///
/// Every admission runs with the table's lock released, as in
/// [`push_clause_admitted`](super::dl_clause::push_clause_admitted), so that the caller's
/// charge callback never runs under the lock. The slot's growth is bounded under the lock,
/// admitted outside it, and checked again under the lock before the push, which another
/// worker's push between the two can have made larger.
pub(super) fn mrep_admit<S: Sink>(x: &mut DlSt, out: &mut S) -> Option<MHeld> {
    if x.mslot != 0 {
        return mrep_get(x, out);
    }
    let tab = match out.dl().mtab.get() {
        Some(t) => t.clone(),
        None => {
            if !out.admit_dl(MTAB_BYTES) {
                return None;
            }
            match out.dl().mtab.set(std::sync::Arc::new(MTab::default())) {
                Ok(()) => out.commit_dl(MTAB_BYTES, MTAB_BYTES),
                Err(lost) => {
                    // the losing table is freed before its reservation goes back, so that
                    // no other admission can count on bytes that are still allocated
                    drop(lost);
                    out.commit_dl(MTAB_BYTES, 0);
                }
            }
            out.dl()
                .mtab
                .get()
                .expect("set above or by another worker")
                .clone()
        }
    };
    enum Step {
        Made(u32, usize),
        Need(usize),
        Overflow,
    }
    let mut guard = DlGuard::new(out);
    loop {
        let step = {
            let mut slots = tab.slots.lock();
            let slot = slots
                .len()
                .checked_add(1)
                .and_then(|n| u32::try_from(n).ok());
            let need =
                vec_grow_bound(&*slots).and_then(|g| g.checked_add(std::mem::size_of::<MRep>()));
            match (slot, need) {
                (Some(slot), Some(need)) if need <= guard.bytes() => {
                    Step::Made(slot, vec_push_delta(&mut *slots, None))
                }
                (Some(_), Some(need)) => Step::Need(need),
                _ => Step::Overflow,
            }
        };
        match step {
            Step::Made(slot, delta) => {
                guard.commit(delta + std::mem::size_of::<MRep>());
                x.mslot = slot;
                return Some(MHeld {
                    tab,
                    slot,
                    m: Some(Box::default()),
                });
            }
            Step::Need(need) => {
                let add = need - guard.bytes();
                if !guard.admit_add(add) {
                    return None;
                }
            }
            Step::Overflow => {
                // the guard refunds what it admitted before the overflow is reported
                drop(guard);
                out.speculative_overflow();
                return None;
            }
        }
    }
}

impl MRep {
    fn bytes(&self) -> usize {
        std::mem::size_of::<MRep>()
            + hash_table_bytes(self.mheld.capacity(), std::mem::size_of::<Lit>())
            + map_vec_bytes(&self.rets)
            + map_vec_bytes(&self.holders)
            + hash_table_bytes(self.hold_set.capacity(), std::mem::size_of::<(Ex, Lit)>())
            + map_vec_bytes(&self.held_at)
            + map_vec_bytes(&self.gbody)
            + hash_table_bytes(self.reach_set.capacity(), std::mem::size_of::<Ex>())
            + map_vec_bytes(&self.regs)
            + hash_table_bytes(self.told.capacity(), std::mem::size_of::<Ex>())
            + map_vec_bytes(&self.units)
    }
}

impl RootSt {
    /// The existential restrictions and constants of the context's edges over `f_e(u)` to
    /// the successor w.
    pub(super) fn edges_to(&self, w: Ex) -> &[(Ex, u32)] {
        self.by_succ.get(&w).map_or(&[][..], |v| v)
    }

    #[cfg(test)]
    pub fn bytes(&self) -> usize {
        self.bytes_poll(&mut |_| Ok::<(), std::convert::Infallible>(()))
            .unwrap_or_else(|e| match e {})
    }

    /// Retained heap and inline bytes of `self`, ticking `tick` across every nested
    /// per-key map table.
    pub fn bytes_poll<E>(&self, tick: &mut impl FnMut(usize) -> Result<(), E>) -> Result<usize, E> {
        Ok(std::mem::size_of::<RootSt>()
            + map_vec_bytes_poll(&self.by_const, tick)?
            + map_vec_bytes_poll(&self.roles_of, tick)?
            + map_vec_bytes_poll(&self.local_roles, tick)?
            + map_vec_bytes_poll(&self.edges, tick)?
            + hash_table_bytes(self.edge_set.capacity(), std::mem::size_of::<(Ex, u32)>())
            + map_vec_bytes_poll(&self.ready, tick)?
            + hash_table_bytes(self.seen.capacity(), std::mem::size_of::<u32>())
            + hash_table_bytes(self.edged.capacity(), std::mem::size_of::<u32>())
            + self.ground.capacity() * std::mem::size_of::<u32>()
            + hash_table_bytes(
                self.ground_positions.capacity(),
                std::mem::size_of::<(u32, u32)>(),
            )
            + hash_table_bytes(
                self.ground_sent_through.capacity(),
                std::mem::size_of::<(Ex, u32)>(),
            )
            + hash_table_bytes(
                self.ground_sent_early.capacity(),
                std::mem::size_of::<(Ex, u32)>(),
            )
            + hash_table_bytes(self.gmarks.capacity(), std::mem::size_of::<u32>())
            + hash_table_bytes(self.succ_set.capacity(), std::mem::size_of::<(Ex, u32)>())
            + map_vec_bytes_poll(&self.by_succ, tick)?
            + map_vec_bytes_poll(&self.pred_pending, tick)?
            + hash_table_bytes(self.seeded_aux.capacity(), std::mem::size_of::<u32>()))
    }

    /// The next position after the contiguous prefix already sent to `w`.
    fn next_ground_send(&self, w: Ex) -> usize {
        self.ground_sent_through
            .get(&w)
            .map_or(0, |&p| p as usize + 1)
    }

    /// Records a delivery before sending it. Ordinary successor replay moves through `ground`
    /// in order. Repair and a send across a gap use an exact key until replay reaches it.
    fn record_ground_send<S: Sink>(
        &mut self,
        w: Ex,
        xid: u32,
        position: Option<u32>,
        out: &mut S,
    ) -> Option<bool> {
        let Some(position) = position else {
            return Self::ins_admit(&mut self.ground_sent_early, (w, xid), out);
        };
        let next = self.next_ground_send(w);
        if (position as usize) < next {
            return Some(false);
        }
        if position as usize > next {
            return Self::ins_admit(&mut self.ground_sent_early, (w, xid), out);
        }
        let sent = &mut self.ground_sent_through;
        if let Some(last) = sent.get_mut(&w) {
            *last = position;
        } else {
            let entry = std::mem::size_of::<(Ex, u32)>();
            let before = sent.capacity();
            let Some(bound) = hash_table_grow_bound(sent.len(), before, 1, entry) else {
                out.speculative_overflow();
                return None;
            };
            if bound > 0 && !out.admit_dl(bound) {
                return None;
            }
            sent.insert(w, position);
            if bound > 0 {
                out.commit_dl(
                    bound,
                    hash_table_bytes(sent.capacity(), entry) - hash_table_bytes(before, entry),
                );
            }
        }
        // Keep the sparse keys append-only so capacity accounting stays exact when a replay
        // crosses one. Later sends in the prefix no longer need to look up the key.
        Some(!self.ground_sent_early.contains(&(w, xid)))
    }

    /// Pre-admits and inserts `v` into `set`. Returns `Some(true)` when inserted,
    /// `Some(false)` when already present, and `None` when refused.
    fn ins_admit<T: std::hash::Hash + Eq, S: Sink>(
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

    /// Pre-admits and pushes `id` to the list of `k` in `map` unless already last.
    fn push_admit<K: std::hash::Hash + Eq, T: PartialEq, S: Sink>(
        map: &mut FxHashMap<K, Vec<T>>,
        k: K,
        id: T,
        out: &mut S,
    ) -> bool {
        if map.get(&k).is_some_and(|v| v.last() == Some(&id)) {
            return true;
        }
        let Some(bound) = map_vec_push_bound(map, &k) else {
            out.speculative_overflow();
            return false;
        };
        if bound > 0 && !out.admit_dl(bound) {
            return false;
        }
        let delta = map_vec_push_dedup(map, k, id);
        if bound > 0 {
            out.commit_dl(bound, delta);
        }
        true
    }
}

/// A role's inverse, the qualified roles' included, for the literals of the root.
#[inline]
fn inv_of<'a>(ix: &'a Index, dx: &'a DlIx) -> impl Fn(Role) -> Option<Role> + Copy + Sync + 'a {
    move |r| dx.inv(ix, r)
}

/// The literal of `l`, which in the root is never true or false but for an equality or
/// inequality of a term with itself.
#[cfg(test)]
#[inline]
fn lit<S: Sink>(ix: &Index, out: &S, l: XLit) -> Made {
    out.dl().lits.lit(
        super::dl_rules::diagonal_literal(ix, l),
        inv_of(ix, dix(ix)),
    )
}

/// The literal of a ground atom `a(u)`.
#[cfg(test)]
#[inline]
fn atom<S: Sink>(ix: &Index, out: &S, a: Ex, u: u32) -> Lit {
    match lit(ix, out, XLit::Atom(a, RTerm::C(u))) {
        Made::Lit(l) => l,
        _ => unreachable!("an atom is a literal"),
    }
}

/// Upper bound on peak growth when pushing one `u32` under each distinct key in `keys`.
fn map_vec_push_keys_bound<K: Eq + std::hash::Hash>(
    m: &FxHashMap<K, Vec<u32>>,
    keys: &[K],
) -> Option<usize> {
    map_vec_push_keys_bound_with(m, keys, || true).expect("a read that never stops")
}

/// [`map_vec_push_keys_bound`], telling `read` of each key it looks up, and `None` once
/// read answers false.
fn map_vec_push_keys_bound_with<K: Eq + std::hash::Hash>(
    m: &FxHashMap<K, Vec<u32>>,
    keys: &[K],
    mut read: impl FnMut() -> bool,
) -> Option<Option<usize>> {
    let mut bound = || -> Result<Option<usize>, ()> {
        let Some(new_vec) = next_vec_cap(0, std::mem::size_of::<u32>())
            .and_then(|c| c.checked_mul(std::mem::size_of::<u32>()))
        else {
            return Ok(None);
        };
        let mut bound = 0usize;
        let mut new_keys = 0usize;
        for k in keys {
            if !read() {
                return Err(());
            }
            let grow = match m.get(k) {
                Some(v) => vec_grow_bound(v),
                None => {
                    new_keys += 1;
                    Some(new_vec)
                }
            };
            let Some(b) = grow.and_then(|g| bound.checked_add(g)) else {
                return Ok(None);
            };
            bound = b;
        }
        Ok(hash_table_grow_bound(
            m.len(),
            m.capacity(),
            new_keys,
            std::mem::size_of::<(K, Vec<u32>)>(),
        )
        .and_then(|t| bound.checked_add(t)))
    };
    bound().ok()
}

/// The literal of `l`, pre-admitting and revalidating any `Lits` growth against `out`.
#[inline]
fn lit_admitted<S: Sink>(ix: &Index, out: &mut S, l: XLit) -> Option<Made> {
    admit_lit(
        super::dl_rules::diagonal_literal(ix, l),
        inv_of(ix, dix(ix)),
        out,
    )
}

/// The literal of a ground atom `a(u)`, pre-admitting any `Lits` growth against `out`.
#[inline]
fn atom_admitted<S: Sink>(ix: &Index, out: &mut S, a: Ex, u: u32) -> Option<Lit> {
    match lit_admitted(ix, out, XLit::Atom(a, RTerm::C(u)))? {
        Made::Lit(l) => Some(l),
        _ => unreachable!("an atom is a literal"),
    }
}

/// Seeds the `owl:Thing`-bodied consequences (inequalities, subsumptions, conjunctions, and
/// empty/`owl:Thing`-bodied clauses) at constant `u` in the root context. Returns `false` if
/// the root derived the empty clause or the run stopped/hit its budget.
fn seed_top<S: Sink>(ix: &Index, st: &mut State, u: u32, out: &mut S) -> bool {
    const INIT_POLL: usize = 256;
    let dx = dix(ix);
    let top_h = ix.head(TOP);
    let trace = super::dl_rules::tracing();
    let poll_init = |st: &mut State, out: &mut S| -> bool {
        st.dl_choices = st.dl_choices.saturating_add(1);
        if st.dl_choices as usize >= INIT_POLL {
            st.dl_choices = 0;
            if !out.go_on() {
                ds(st).store.interrupted = true;
                return false;
            }
        }
        true
    };
    // the empty clause the root derived waits on its list, and the rest of the start derives
    // nothing that matters after it (item 1260)
    let ended = |st: &State, out: &S| {
        st.bottom
            || out
                .dl()
                .root_empty
                .load(std::sync::atomic::Ordering::Relaxed)
    };
    let emit = |st: &mut State, head: Vec<Lit>, rule: &'static str, out: &mut S| -> bool {
        if ended(st, out) {
            return false;
        }
        if out.stopped() {
            ds(st).store.interrupted = true;
            return false;
        }
        if trace {
            let lits = &out.dl().lits;
            eprintln!("TR R {rule} [] -> {}", super::dl_rules::tr(ix, lits, &head));
        }
        derive(ix, st, (Vec::new(), head), out);
        if ended(st, out) {
            return false;
        }
        if out.stopped() {
            ds(st).store.interrupted = true;
            return false;
        }
        poll_init(st, out)
    };
    if let Some(es) = dx.ne_of.get(&TOP) {
        for (i, &a) in es.iter().enumerate() {
            for &b in &es[i + 1..] {
                let Some(m) = lit_admitted(ix, out, XLit::Ne(RTerm::Fc(a, u), RTerm::Fc(b, u)))
                else {
                    ds(st).store.interrupted = true;
                    return false;
                };
                if let Made::Lit(l) = m
                    && !emit(st, vec![l], "hyperc", out)
                {
                    return false;
                }
            }
        }
    }
    for &t in &dx.top_emit {
        let Some(l) = atom_admitted(ix, out, t, u) else {
            ds(st).store.interrupted = true;
            return false;
        };
        if !emit(st, vec![l], "hyperc", out) {
            return false;
        }
    }
    for &(p, k) in ix.conj_of(top_h) {
        if p == TOP && !dx.is_top_pure_univ(k) {
            let Some(l) = atom_admitted(ix, out, k, u) else {
                ds(st).store.interrupted = true;
                return false;
            };
            if !emit(st, vec![l], "hyperc", out) {
                return false;
            }
        } else if !poll_init(st, out) {
            return false;
        }
    }
    if let Some(ids) = dx.by_body.get(&TOP) {
        for &cl in ids {
            let (body, head) = &dx.clauses[cl as usize];
            // Only empty/`TOP`-only bodies fire unconditionally at every constant.
            if !body.iter().all(|&a| a == TOP) {
                if !poll_init(st, out) {
                    return false;
                }
                continue;
            }
            let Some(head_bytes) = head.len().checked_mul(std::mem::size_of::<Lit>()) else {
                out.speculative_overflow();
                ds(st).store.interrupted = true;
                return false;
            };
            let mut head_guard = DlGuard::new(out);
            if head_bytes > 0 && !head_guard.admit_add(head_bytes) {
                ds(st).store.interrupted = true;
                return false;
            }
            let mut lits = Vec::with_capacity(head.len());
            for &a in head.iter() {
                let Some(l) = atom_admitted(ix, &mut head_guard, a, u) else {
                    ds(st).store.interrupted = true;
                    return false;
                };
                lits.push(l);
                st.dl_choices = st.dl_choices.saturating_add(1);
                if st.dl_choices as usize >= INIT_POLL {
                    st.dl_choices = 0;
                    if !head_guard.go_on() {
                        ds(st).store.interrupted = true;
                        return false;
                    }
                }
            }
            if st.bottom {
                return false;
            }
            if head_guard.stopped() {
                ds(st).store.interrupted = true;
                return false;
            }
            if trace {
                let dl_lits = &head_guard.dl().lits;
                eprintln!(
                    "TR R hyperc [] -> {}",
                    super::dl_rules::tr(ix, dl_lits, &lits)
                );
            }
            let consumed = derive_covered(
                ix,
                st,
                (Vec::new(), lits),
                head_guard.bytes(),
                &mut head_guard,
            );
            if consumed {
                let _ = head_guard.take();
            }
            drop(head_guard);
            if ended(st, out) {
                return false;
            }
            if out.stopped() {
                ds(st).store.interrupted = true;
                return false;
            }
            if !poll_init(st, out) {
                return false;
            }
        }
    }
    true
}

/// When an auxiliary constant of the Nom rule first reaches the root, seeds its
/// `owl:Thing` consequences once so functional, inverse-functional, and global axioms
/// hold of auxiliary constants as they do of original constants.
fn seed_aux<S: Sink>(ix: &Index, st: &mut State, u: u32, out: &mut S) -> bool {
    let dx = dix(ix);
    let Some(nom) = dx.nom.as_deref() else {
        return true;
    };
    if u < nom.first()
        || st.bottom
        || out
            .dl()
            .root_empty
            .load(std::sync::atomic::Ordering::Relaxed)
    {
        return true;
    }
    if out.stopped() {
        mark_interrupted(st);
        return false;
    }
    let Some(x) = ds_admit(st, out) else {
        return false;
    };
    let Some(r) = root_admit(x, out) else {
        x.store.interrupted = true;
        return false;
    };
    match RootSt::ins_admit(&mut r.seeded_aux, u, out) {
        Some(true) => {}
        Some(false) => return true,
        None => {
            x.store.interrupted = true;
            return false;
        }
    }
    seed_top(ix, st, u, out)
}

/// Starts the root: `⊤ → N_u(u)` for every constant u, and what the ontology's clauses with
/// the body `owl:Thing` give u, streamed directly through [`derive`] with pre-admission of
/// `Lits` and `Store` growth so large constants-times-TOP inputs never accumulate an
/// unbounded `Found` collection before checking bounds.
pub fn init<S: Sink>(ix: &Index, st: &mut State, out: &mut S) {
    const INIT_POLL: usize = 256;
    st.init = true;
    let Some(x) = ds_admit(st, out) else {
        return;
    };
    if root_admit(x, out).is_none() {
        x.store.interrupted = true;
        return;
    }
    if out.dl().mrepair & MREPAIR_ON != 0 {
        let Some(mut m) = mrep_admit(x, out) else {
            x.store.interrupted = true;
            return;
        };
        m.reached = true;
    }
    let dx = dix(ix);
    let trace = super::dl_rules::tracing();
    let ended = |st: &State, out: &S| {
        st.bottom
            || out
                .dl()
                .root_empty
                .load(std::sync::atomic::Ordering::Relaxed)
    };
    for &(u, n) in &dx.consts {
        if ended(st, out) {
            break;
        }
        if out.stopped() {
            ds(st).store.interrupted = true;
            return;
        }
        let Some(nu) = atom_admitted(ix, out, n, u) else {
            ds(st).store.interrupted = true;
            return;
        };
        if trace {
            let lits = &out.dl().lits;
            eprintln!("TR R init [] -> {}", super::dl_rules::tr(ix, lits, &[nu]));
        }
        derive(ix, st, (Vec::new(), vec![nu]), out);
        if ended(st, out) {
            return;
        }
        if out.stopped() {
            ds(st).store.interrupted = true;
            return;
        }
        st.dl_choices = st.dl_choices.saturating_add(1);
        if st.dl_choices as usize >= INIT_POLL {
            st.dl_choices = 0;
            if !out.go_on() {
                ds(st).store.interrupted = true;
                return;
            }
        }
        if !seed_top(ix, st, u, out) {
            return;
        }
    }
}

/// Runs the root's rules on up to `budget` clauses of its store, as
/// [`super::dl_rules::flush`] does for the other contexts. A stop of the run while the
/// rules process a clause ends the flush before the clause is offered, and so does the
/// empty clause the root derives, which waits on the root's own list until the activation
/// applies it and sends it to every context registered with the root. An activation of a
/// run in steps gives way after the clause it offered once it derived its share or passed
/// the bound by its own count, as [`super::dl_rules::flush`] does, although no rooted run
/// takes the stepped driver today (item 1260).
pub fn flush<S: Sink>(ix: &Index, st: &mut State, out: &mut S, budget: usize) -> usize {
    let dx = dix(ix);
    let inv = inv_of(ix, dx);
    let aux = dx.nom.as_deref().map_or(u32::MAX, |n| n.first());
    let mut n = 0;
    // the activation applied the root's own conclusions before its flush, the empty clause
    // of an earlier derivation among them
    let empty = &out.dl().root_empty;
    if empty.load(std::sync::atomic::Ordering::Relaxed) {
        empty.store(false, std::sync::atomic::Ordering::Relaxed);
    }
    let mut max_guard = Guard::new(out);
    let mut max: Vec<Lit> = Vec::new();
    while n < budget {
        if st.bottom {
            break;
        }
        let Some(x) = st.extra.as_mut().and_then(|x| x.dl.as_deref_mut()) else {
            break;
        };
        let Some(id) = x.store.peek_live(max_guard.dl()) else {
            break;
        };
        let Some((views_bytes, max_realloc)) =
            x.store.next_scratch_bound(id, true, &max, max.capacity())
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
        let ground_total = super::dl_clause::ground_total();
        let bound = {
            let o = Rooted {
                ix,
                lits: &max_guard.dl().lits,
                inv: &inv,
                ground_total,
                total_named: false,
            };
            x.store.next_prepare_stage_id(&o, false, id, &mut max)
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
            let o = Rooted {
                ix,
                lits: &max_guard.dl().lits,
                inv: &inv,
                ground_total,
                total_named: false,
            };
            x.store.next_commit(ix, Some(&o), id, &max, max_guard.dl())
        };
        max_guard.commit_dl(bound, delta);
        index_consts(ix, x, &max, id, &mut max_guard);
        if max_guard.stopped() {
            x.store.interrupted = true;
            break;
        }
        #[cfg(test)]
        {
            if max_guard.dl().merge_enabled()
                && const_eq(&max_guard, &x.store.clauses[id as usize].c, inv, aux).is_some()
            {
                if !harvest_and_halt_merge(x, inv, aux, &mut max_guard) {
                    x.store.interrupted = true;
                }
                break;
            }
            let split_mode = max_guard.dl().split_mode();
            if split_mode.discovers_eq() {
                let mut scan = Scan(0);
                let cand = disj_const_eq_sink(
                    &x.store.clauses[id as usize].c,
                    id as usize,
                    &mut max_guard,
                    inv,
                    &mut scan,
                );
                scan.charge_pending(&mut max_guard);
                if max_guard.stopped() {
                    x.store.interrupted = true;
                    break;
                }
                if let Some(cand) = cand {
                    // ALWAYS POPULATE `best` + atomic hints for both pure and mixed clauses,
                    // regardless of current work count.
                    max_guard.dl().record_split_cand(cand);
                    if cand.prio == 2
                        && (split_mode.eager_pure()
                            || (split_mode.eq_at_probe() && max_guard.dl().split_probe() == 0))
                    {
                        let won = {
                            let mut slot = max_guard.dl().split_slot.lock();
                            if slot.winner.is_none() {
                                slot.winner = Some(cand);
                                let won = max_guard.publish_split_stop();
                                if !won {
                                    slot.winner = None;
                                }
                                won
                            } else {
                                false
                            }
                        };
                        if won {
                            max_guard.wake_split_stop();
                            break;
                        }
                        if max_guard.stopped() {
                            x.store.interrupted = true;
                            break;
                        }
                    }
                }
            }
        }
        let c_bytes = {
            let c = &x.store.clauses[id as usize].c;
            (c.body().len() + c.head().len()) * std::mem::size_of::<Lit>()
        };
        let Some(live_need) = (max.capacity() * std::mem::size_of::<Lit>()).checked_add(c_bytes)
        else {
            max_guard.speculative_overflow();
            x.store.interrupted = true;
            break;
        };
        if !max_guard.ensure_admitted(live_need) {
            x.store.interrupted = true;
            break;
        }
        n += 1;
        let c = x.store.clauses[id as usize].c.clone();
        if aux != u32::MAX {
            let meter = Meter::checks();
            let mut ok = true;
            for &l in c.body().iter().chain(max.iter()) {
                if !meter.read(1, &max_guard) {
                    mark_interrupted(st);
                    ok = false;
                    break;
                }
                let (ts, tn) = terms_of(max_guard.dl().lits.view(l, inv));
                for &t in &ts[..tn] {
                    if let RTerm::C(u) | RTerm::Fc(_, u) = t
                        && u >= aux
                        && !seed_aux(ix, st, u, &mut max_guard)
                    {
                        ok = false;
                        break;
                    }
                }
                if !ok {
                    break;
                }
            }
            if !ok
                || st.bottom
                || max_guard
                    .dl()
                    .root_empty
                    .load(std::sync::atomic::Ordering::Relaxed)
            {
                drop(c);
                max_guard.release_to(max.capacity() * std::mem::size_of::<Lit>());
                break;
            }
        }
        process(ix, st, &c, &max, &mut max_guard);
        if max_guard.stopped() {
            mark_interrupted(st);
            break;
        }
        if max_guard
            .dl()
            .root_empty
            .load(std::sync::atomic::Ordering::Relaxed)
        {
            break;
        }
        offer(ix, st, id, &c, &mut max_guard);
        m_offer(ix, st, id, &c, &mut max_guard);
        drop(c);
        max_guard.release_to(max.capacity() * std::mem::size_of::<Lit>());
        // an activation of a run in steps that derived its share, or passed the bound by
        // its own count, gives way after the clause it offered, as the other contexts do
        if max_guard.stopped() || max_guard.pause() {
            break;
        }
    }
    n
}

/// Returns `(min(u, v), max(u, v))` when `c` is an unconditional root unit constant
/// equality `⊤ → u ≈ v` with `u != v` and neither constant skipped by `DlRun::merge_skip`.
/// Strictly rejects non-empty bodies, disjunctions, inequalities, and function/variable
/// terms.
#[cfg(test)]
fn const_eq<S: Sink>(
    out: &S,
    c: &Clause,
    inv: impl Fn(Role) -> Option<Role> + Copy,
    aux: u32,
) -> Option<(u32, u32)> {
    if !c.body().is_empty() || c.head().len() != 1 {
        return None;
    }
    let XLit::Eq(RTerm::C(u), RTerm::C(v)) = out.dl().lits.view(c.head()[0], inv) else {
        return None;
    };
    // an auxiliary constant of the Nom rule names no individual to merge
    if u == v || u >= aux || v >= aux {
        return None;
    }
    if let Some(skip) = out.dl().merge_skip
        && (u == skip || v == skip)
    {
        return None;
    }
    Some((u.min(v), u.max(v)))
}

/// Harvests every live empty-body unit constant equality in the root's store (both
/// processed and waiting, including the popped clause still live in `x.store.clauses`)
/// using two metered passes with pre-admitted exact capacity, publishes `STOP_MERGE` via
/// CAS, and transfers ownership and its single memory debit to `DlRun::merged`.
///
/// Returns `true` only when this call won `STOP_MERGE` and published the payload.
/// Returns `false` if any bound, memory refusal, cancellation, timeout, or racing stop
/// intervened, leaving no leaked debit or stale payload.
#[cfg(test)]
fn harvest_and_halt_merge<S: Sink>(
    x: &mut DlSt,
    inv: impl Fn(Role) -> Option<Role> + Copy,
    aux: u32,
    out: &mut S,
) -> bool {
    let mut count = 0usize;
    let mut scan = Scan(0);
    for (clause_id, s) in x.store.clauses.iter().enumerate() {
        if !scan.read(1, out) {
            return false;
        }
        if !x.store.is_dead(clause_id) && const_eq(out, &s.c, inv, aux).is_some() {
            count += 1;
        }
    }
    scan.end(out);
    if !out.go_on() || count == 0 {
        return false;
    }
    let Some(bytes) = count.checked_mul(std::mem::size_of::<(u32, u32)>()) else {
        out.speculative_overflow();
        return false;
    };
    let mut pair_guard = DlGuard::new(out);
    if !pair_guard.admit_add(bytes) {
        return false;
    }
    let mut pairs: Vec<(u32, u32)> = Vec::with_capacity(count);
    let mut scan2 = Scan(0);
    for (clause_id, s) in x.store.clauses.iter().enumerate() {
        if !scan2.read(1, &mut pair_guard) {
            return false;
        }
        if !x.store.is_dead(clause_id)
            && let Some(p) = const_eq(&pair_guard, &s.c, inv, aux)
        {
            debug_assert!(pairs.len() < count);
            pairs.push(p);
        }
    }
    scan2.end(&mut pair_guard);
    if !pair_guard.go_on() {
        return false;
    }
    let Some(kept) = pairs
        .capacity()
        .checked_mul(std::mem::size_of::<(u32, u32)>())
    else {
        pair_guard.speculative_overflow();
        return false;
    };
    if kept > pair_guard.bytes() && !pair_guard.admit_add(kept - pair_guard.bytes()) {
        return false;
    }
    if !pair_guard.halt_merge() {
        return false;
    }
    pair_guard.dl().set_merged(pairs, kept);
    pair_guard.commit(kept);
    true
}

/// Literals scanned between cooperative polls in [`disj_const_eq`].
#[cfg(test)]
const HEAD_POLL_EVERY: usize = 1024;

#[cfg(test)]
fn inspect_split_lit(
    lit: Lit,
    dl: &super::dl_rules::DlRun,
    inv: impl Fn(Role) -> Option<Role> + Copy,
    all_pos_const_eq: &mut bool,
    best_pair: &mut Option<(u32, u32, u32, u32)>,
) {
    match dl.lits.view(lit, inv) {
        XLit::Eq(RTerm::C(a), RTerm::C(b)) => {
            if a == b {
                return;
            }
            let ra = dl.const_rank.get(a as usize).copied().unwrap_or(u32::MAX);
            let rb = dl.const_rank.get(b as usize).copied().unwrap_or(u32::MAX);
            if ra == u32::MAX || rb == u32::MAX || ra == rb {
                return;
            }
            let pair_id = (a.min(b), a.max(b));
            if dl.branch_neq.binary_search(&pair_id).is_ok() {
                return;
            }
            let cand_pair = if ra < rb {
                (ra, rb, a, b)
            } else {
                (rb, ra, b, a)
            };
            if best_pair.is_none_or(|cur| (cand_pair.0, cand_pair.1) < (cur.0, cur.1)) {
                *best_pair = Some(cand_pair);
            }
        }
        _ => {
            *all_pos_const_eq = false;
        }
    }
}

/// Inspects a live empty-body root clause with `head().len() >= 2` during `dl_root::flush`,
/// charging every completed block of reads to `out` before polling `out.go_on()`.
#[cfg(test)]
fn disj_const_eq_sink<S: Sink>(
    c: &Clause,
    slot_id: usize,
    out: &mut S,
    inv: impl Fn(Role) -> Option<Role> + Copy,
    scan: &mut Scan,
) -> Option<super::dl_rules::SplitCand> {
    if !c.body().is_empty() || c.head().len() < 2 {
        return None;
    }
    let clause_id = u32::try_from(slot_id).ok()?;
    let head = c.head();
    let mut all_pos_const_eq = true;
    let mut best_pair: Option<(u32, u32, u32, u32)> = None;
    for (idx, &lit) in head.iter().enumerate() {
        scan.0 = scan.0.saturating_add(1);
        if idx > 0 && idx % HEAD_POLL_EVERY == 0 {
            scan.charge_pending(out);
            if !out.go_on() {
                return None;
            }
        }
        inspect_split_lit(lit, out.dl(), inv, &mut all_pos_const_eq, &mut best_pair);
    }
    let (rank_lo, rank_hi, u_id, v_id) = best_pair?;
    Some(super::dl_rules::SplitCand {
        epoch: out.dl().split_epoch(),
        prio: if all_pos_const_eq { 2 } else { 1 },
        head_len: u32::try_from(head.len()).unwrap_or(u32::MAX),
        rank_lo,
        rank_hi,
        u_id,
        v_id,
        clause_id,
    })
}

/// Inspects a live empty-body root clause with `head().len() >= 2` for an eligible
/// undecided disjunctive constant equality (`XLit::Eq(RTerm::C(a), RTerm::C(b))`).
///
/// Scans every literal in `c.head()`, metering reads under `scan` and polling `poll()`
/// every [`HEAD_POLL_EVERY`] literals. Returns `None` when stopped, ineligible, or when
/// every constant-equality disjunct is already decided in `dl.branch_neq`.
#[cfg(test)]
pub(crate) fn disj_const_eq(
    c: &Clause,
    slot_id: usize,
    dl: &super::dl_rules::DlRun,
    inv: impl Fn(Role) -> Option<Role> + Copy,
    scan: &mut Scan,
    poll: &mut impl FnMut(&mut usize) -> bool,
) -> Option<super::dl_rules::SplitCand> {
    if !c.body().is_empty() || c.head().len() < 2 {
        return None;
    }
    let clause_id = u32::try_from(slot_id).ok()?;
    let head = c.head();
    let mut all_pos_const_eq = true;
    let mut best_pair: Option<(u32, u32, u32, u32)> = None; // (rank_lo, rank_hi, u_id, v_id)
    for (idx, &lit) in head.iter().enumerate() {
        scan.0 = scan.0.saturating_add(1);
        if idx > 0 && idx % HEAD_POLL_EVERY == 0 && !poll(&mut scan.0) {
            return None;
        }
        inspect_split_lit(lit, dl, inv, &mut all_pos_const_eq, &mut best_pair);
    }
    let (rank_lo, rank_hi, u_id, v_id) = best_pair?;
    Some(super::dl_rules::SplitCand {
        epoch: dl.split_epoch(),
        prio: if all_pos_const_eq { 2 } else { 1 },
        head_len: u32::try_from(head.len()).unwrap_or(u32::MAX),
        rank_lo,
        rank_hi,
        u_id,
        v_id,
        clause_id,
    })
}

/// Metered, cooperatively polled rescan of the root clause store under `root_st` when
/// `SplitSlot::best` was killed by subsumption or was empty at probe time.
#[cfg(test)]
pub(super) fn rescan_split_cand(
    ix: &Index,
    x: &DlSt,
    dl: &super::dl_rules::DlRun,
    poll: &mut impl FnMut() -> bool,
) -> Option<super::dl_rules::SplitCand> {
    let inv = inv_of(ix, dix(ix));
    let mut best: Option<super::dl_rules::SplitCand> = None;
    let mut scan = Scan(0);
    let mut charge_reads = |reads: &mut usize| -> bool {
        let work = *reads / WORK_READS;
        if work > 0 {
            dl.count(work);
            *reads %= WORK_READS;
        }
        poll()
    };
    for (slot_id, s) in x.store.clauses.iter().enumerate() {
        scan.0 = scan.0.saturating_add(1);
        if scan.0 >= M_SCAN && !charge_reads(&mut scan.0) {
            return None;
        }
        if x.store.is_dead(slot_id) {
            continue;
        }
        if let Some(cand) = disj_const_eq(&s.c, slot_id, dl, inv, &mut scan, &mut charge_reads)
            && best.is_none_or(|cur| cand.cmp_key() < cur.cmp_key())
        {
            best = Some(cand);
        }
        if scan.0 >= M_SCAN && !charge_reads(&mut scan.0) {
            return None;
        }
    }
    if scan.0 > 0 && !charge_reads(&mut scan.0) {
        return None;
    }
    best
}

/// Lists the processed clause `id` of a context by the constants of its maximal literals
/// `max`, in the context's indexes by constant, before the rules so that a clause meets
/// itself.
pub(super) fn index_consts<S: Sink>(
    ix: &Index,
    x: &mut super::dl_rules::DlSt,
    max: &[Lit],
    id: u32,
    out: &mut S,
) {
    let inv = inv_of(ix, dix(ix));
    for &l in max {
        match out.dl().lits.view(l, inv) {
            XLit::Atom(b, RTerm::C(u)) if dix(ix).may_have_universal(b) => {
                let Some(r) = root_admit(x, out) else {
                    x.store.interrupted = true;
                    return;
                };
                if !RootSt::push_admit(&mut r.by_const, u, (id, l), out) {
                    x.store.interrupted = true;
                    return;
                }
            }
            v @ XLit::Role(_, a, b) if matches!(a, RTerm::C(_)) || matches!(b, RTerm::C(_)) => {
                let Some(r) = root_admit(x, out) else {
                    x.store.interrupted = true;
                    return;
                };
                if let Some((s, _)) = to_const(v, inv)
                    && !RootSt::push_admit(&mut r.local_roles, s, (id, l), out)
                {
                    x.store.interrupted = true;
                    return;
                }
                for t in [a, b] {
                    if let RTerm::C(u) = t
                        && !RootSt::push_admit(&mut r.roles_of, u, id, out)
                    {
                        x.store.interrupted = true;
                        return;
                    }
                }
            }
            _ => {}
        }
    }
}

/// The rules on one clause of the root's store, whose maximal literals are `max`.
fn process<S: Sink>(ix: &Index, st: &mut State, c: &Clause, max: &[Lit], out: &mut S) {
    let dx = dix(ix);
    let me = dx.root.expect("a rooted run");
    // Declare `found_guard` strictly before `found` so LIFO drop always frees `found`
    // before releasing pre-admitted bytes, including on early return or panic unwind.
    let mut found_guard = Guard::new(out);
    let mut found = Found::default();
    found.root = true;
    if super::dl_rules::tracing() {
        let lits = &found_guard.dl().lits;
        eprintln!(
            "TR P R - {} -> {}",
            super::dl_rules::tr(ix, lits, c.body()),
            super::dl_rules::tr(ix, lits, c.head())
        );
    }
    if !join_body(ix, st, c, &mut found, &mut found_guard) {
        mark_interrupted(st);
        return;
    }
    for &l in max {
        if found_guard.stopped() {
            mark_interrupted(st);
            return;
        }
        let Some(prem_bytes) = super::dl_rules::side_bytes(c, l) else {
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
        debug_assert_eq!(super::dl_rules::side_cap_bytes(&prem), prem_bytes);
        found.set_extra_bytes(prem_bytes);
        let q = super::dl_eq::Eqs {
            ix,
            dx,
            root: true,
            query: None,
        };
        if !q.on_max(st, l, &prem, &mut found, &mut found_guard, false, false) {
            mark_interrupted(st);
            return;
        }
        if !join_head(ix, st, c, l, &prem, &mut found, &mut found_guard, false) {
            mark_interrupted(st);
            return;
        }
        let v = found_guard.dl().lits.view(l, inv_of(ix, dx));
        if ground_trigger(v) {
            ground_out(ix, st, l, &mut found_guard);
        }
        if !at_consts(ix, me, st, l, v, &prem, &mut found, &mut found_guard, false) {
            mark_interrupted(st);
            return;
        }
        drop(prem);
        found.set_extra_bytes(0);
        found_guard.release_to(found.held_bytes());
    }
    debug_assert_eq!(found.extra_bytes(), 0);
    drain_with_admitted(ix, st, found, &mut found_guard, &RootDerive);
}

/// The rules at the constants on a new premise `prem` of the context `me` whose maximal
/// literal is `l`, viewed as `v`: Succ over each successor term `f_e(u)` of v, with the
/// markers of an atom over it and Pred with the clauses the successor already sent, Hyper
/// with x bound to u on a ground atom `B(u)`, and the universal restrictions of the
/// constant's holders on a role atom with a constant at an end.
#[allow(clippy::too_many_arguments)]
fn at_consts<S: Sink>(
    ix: &Index,
    me: Ex,
    st: &mut State,
    l: Lit,
    v: XLit,
    prem: &Side,
    found: &mut Found,
    out: &mut Guard<'_, S>,
    gbody: bool,
) -> bool {
    let dx = dix(ix);
    if dx.counting && !count::on_max(ix, st, v, prem, gbody, found, out) {
        return false;
    }
    if dx.counting && !dx.is_root(me) && !count::nom(ix, st, v, prem, found, out) {
        return false;
    }
    let (ts, n) = terms_of(v);
    for k in 0..n {
        let RTerm::Fc(e, u) = ts[k] else { continue };
        if ts[..k].contains(&ts[k]) {
            continue;
        }
        let w = succ_at(ix, me, st, e, u, found, out);
        if out.stopped() {
            return false;
        }
        if let XLit::Atom(a, _) = v {
            super::dl_rules::send_hyp(ix, st, w, a, out);
        }
        if let Some(cids) = dl(st).and_then(|x| x.pred_in.get(&w)) {
            for &cid in cids {
                if !root_pred(ix, st, e, u, cid, Some((l, prem)), found, out) {
                    mark_interrupted(st);
                    return false;
                }
            }
        }
    }
    match v {
        XLit::Atom(d, RTerm::C(u)) => hyper_at(ix, st, out, d, u, prem, found, gbody),
        v @ XLit::Role(..) => {
            let (ends, n) = from(v, inv_of(ix, dx));
            for &(u, s, t) in &ends[..n] {
                if !on_role(ix, st, out, s, u, t, prem, found, gbody) {
                    return false;
                }
            }
            if let Some((s, u)) = to_const(v, inv_of(ix, dx))
                && !univ_to_const(ix, st, out, s, u, prem, found)
            {
                return false;
            }
            true
        }
        _ => true,
    }
}

/// The role atom `v` read from `x` to a constant: `(s, u)` for `s(x, u)`, by the inverse
/// role when x is its second term.
fn to_const(v: XLit, inv: impl Fn(Role) -> Option<Role>) -> Option<(Role, u32)> {
    match v {
        XLit::Role(s, RTerm::X, RTerm::C(u)) => Some((s, u)),
        XLit::Role(s, RTerm::C(u), RTerm::X) => inv(s).map(|i| (i, u)),
        _ => None,
    }
}

/// Hyper on a new premise `prem` of the role atom `s(x, u)` with the universal restrictions
/// that the holders of `x` stand for: `∀t.C(x) ∧ s(x, u) → C(u)` for `s ⊑ t`, with the
/// unit holders and the clauses whose maximal literal is a holder over `x`. The inference
/// is local to the context, since no predecessor sees `s(x, u)`, so a selected premise
/// takes part.
fn univ_to_const<S: Sink>(
    ix: &Index,
    st: &State,
    out: &mut Guard<'_, S>,
    s: Role,
    u: u32,
    prem: &Side,
    found: &mut Found,
) -> bool {
    found.rule = "univc";
    let dx = dix(ix);
    let meter = Meter::checks();
    let supers: &[Role] = if s < dx.base {
        ix.roles
            .sup
            .get(s as usize)
            .filter(|v| !v.is_empty())
            .map_or(std::slice::from_ref(&s), Vec::as_slice)
    } else {
        std::slice::from_ref(&s)
    };
    let store = dl(st).map(|d| &d.store);
    let mut join = |holder: Ex, filler: Ex, out: &mut Guard<'_, S>| {
        if !meter.read(1, &*out) {
            return false;
        }
        if dx.is_top_pure_univ(filler) {
            return true;
        }
        let mut emit = |body: &[Lit], head: &[Lit], pivot: Option<Lit>, out: &mut Guard<'_, S>| {
            let Some(made) = lit_admitted(ix, out, XLit::Atom(filler, RTerm::C(u))) else {
                return false;
            };
            if let Made::Lit(m) = made {
                let Some(bytes) = side_parts_bytes(prem, body, head, pivot, Some(m)) else {
                    out.speculative_overflow();
                    return false;
                };
                return found.push_admitted(
                    bytes,
                    || merge_parts(prem, body, head, pivot, Some(m)),
                    out,
                );
            }
            true
        };
        if holder == TOP || st.subs.contains(&holder) {
            return emit(&[], &[], None, out);
        }
        if let Some(store) = store {
            for &id in store.by_x.get(&holder).into_iter().flatten() {
                if !meter.read(1, &*out) {
                    return false;
                }
                let clause = &store.clauses[id as usize];
                if !store.is_dead(id as usize)
                    && !emit(clause.c.body(), clause.c.head(), Some(Lit::x(holder)), out)
                {
                    return false;
                }
            }
        }
        true
    };
    for &t in supers {
        if !meter.read(1, &*out) {
            return false;
        }
        let first = dx.universal_rows.partition_point(|&(r, _, _)| r < t);
        let tail = &dx.universal_rows[first..];
        let rows = &tail[..tail.partition_point(|&(r, _, _)| r == t)];
        if !visit_universal_postings(rows, st, &meter, out, &mut join) {
            return false;
        }
    }
    true
}

/// Visits matching postings by role or by local holder, whichever side is smaller.
fn visit_universal_postings<S: Sink>(
    rows: &[(Role, Ex, Ex)],
    st: &State,
    meter: &Meter,
    out: &mut Guard<'_, S>,
    mut join: impl FnMut(Ex, Ex, &mut Guard<'_, S>) -> bool,
) -> bool {
    let store = dl(st).map(|d| &d.store);
    let candidates = 1 + st.subs.len() + store.map_or(0, |store| store.by_x.len());
    if rows.len() <= candidates {
        for &(_, holder, filler) in rows {
            if !join(holder, filler, out) {
                return false;
            }
        }
    } else {
        // Probe the role's sorted postings once per distinct local holder.
        let mut probe = |holder: Ex, out: &mut Guard<'_, S>| {
            if !meter.read(1, &*out) {
                return false;
            }
            let first = rows.partition_point(|&(_, h, _)| h < holder);
            rows[first..]
                .iter()
                .take_while(|&&(_, h, _)| h == holder)
                .all(|&(_, _, filler)| join(holder, filler, out))
        };
        if !probe(TOP, out) || !st.subs.iter().all(|&h| h == TOP || probe(h, out)) {
            return false;
        }
        if let Some(store) = store {
            for &h in store.by_x.keys() {
                if !meter.read(1, &*out) || (h != TOP && !st.subs.contains(&h) && !probe(h, out)) {
                    return false;
                }
            }
        }
    }
    true
}

/// Hyper on a new premise `prem` of a holder `d(x)` of universal restrictions with the
/// processed role atoms from `x` to a constant: `∀t.C(x) ∧ s(x, u) → C(u)` for `s ⊑ t`,
/// the other arrival order of [`univ_to_const`].
pub(super) fn univ_from_x<S: Sink>(
    ix: &Index,
    st: &State,
    d: Ex,
    prem: &Side,
    found: &mut Found,
    out: &mut Guard<'_, S>,
) -> bool {
    found.rule = "univx";
    let dx = dix(ix);
    let mut has_any = false;
    for_each_all(ix, d, |_, _| {
        has_any = true;
        false
    });
    if !has_any {
        return true;
    }
    let Some(x) = dl(st) else { return true };
    let Some(r) = x.root.as_deref() else {
        return true;
    };
    let inv = inv_of(ix, dx);
    let meter = Meter::checks();
    for_each_all(ix, d, |t, b| {
        if dx.is_top_pure_univ(b) {
            return true;
        }
        for (&s, pivots) in &r.local_roles {
            if !meter.read(1, &*out) {
                return false;
            }
            if !dx.sub(ix, s, t) {
                continue;
            }
            for &(i, l) in pivots {
                if !meter.read(1, &*out) {
                    return false;
                }
                let c = &x.store.clauses[i as usize];
                if x.store.is_dead(i as usize) {
                    continue;
                }
                let (_, u) =
                    to_const(out.dl().lits.view(l, inv), inv).expect("indexed local role pivot");
                let Some(made) = lit_admitted(ix, out, XLit::Atom(b, RTerm::C(u))) else {
                    return false;
                };
                if let Made::Lit(m) = made {
                    let Some(bytes) =
                        side_parts_bytes(prem, c.c.body(), c.c.head(), Some(l), Some(m))
                    else {
                        out.speculative_overflow();
                        return false;
                    };
                    if !found.push_admitted(
                        bytes,
                        || merge_parts(prem, c.c.body(), c.c.head(), Some(l), Some(m)),
                        out,
                    ) {
                        return false;
                    }
                }
            }
        }
        true
    })
}

/// Visits each live premise whose maximal literal is `l` directly from the borrowed store
/// without allocating an intermediate `Vec<Side>`, including selected clauses when `sel` is
/// set, stopping early when `cb` returns `false`. Passes `(body, head, without)`.
fn for_each_partner_of(
    st: &State,
    l: Lit,
    sel: bool,
    mut cb: impl FnMut(&[Lit], &[Lit], Option<Lit>) -> bool,
) -> bool {
    let Some(d) = dl(st) else {
        return true;
    };
    for &i in d.store.by_xl.get(&l).into_iter().flatten() {
        let s = &d.store.clauses[i as usize];
        if !d.store.is_dead(i as usize) && (sel || !s.sel) && !cb(s.c.body(), s.c.head(), Some(l)) {
            return false;
        }
    }
    true
}

/// How [`for_each_partner_at_mode`] filters `gbody`-cut stored partners of a constant atom.
#[derive(Clone, Copy)]
enum PartnerMode {
    /// Empty-body incoming premise without a dominated local head (binary rules): accept
    /// `!s.gbody` plus `s.gbody` clauses whose head carries a dominated local literal under
    /// `a(u)`.
    Normal,
    /// Uncut, non-dominated partners only (`!s.gbody && !dom`): keeps the uncut product
    /// of a 3+-body rule strictly disjoint from the per-position dominated products.
    UncutNonDom,
    /// Every live stored partner: used when another participating premise in this product
    /// is guaranteed to carry a dominated local head.
    AnyLive,
    /// Only live stored partners whose head carries a dominated local literal under `a(u)`.
    DominatedOnly,
    /// Only live stored partners whose head does NOT carry a dominated local literal under
    /// `a(u)`: keeps earlier positions disjoint across per-position dominated products in
    /// 3+-body rules.
    NonDom,
}

/// Visits each live, un-`gbody`-cut (or dominated-local-head) premise of `a(u)` directly from
/// the borrowed store in store order without allocating an intermediate partner buffer or
/// interning missing literals, calling `f` with `(partner_body, partner_head, without_lit,
/// fact)`. Each entry of the store's index and each head literal inspected by the domination
/// predicate is a read of `meter` (item 1280), and the visit is false once a check of the
/// bounds stopped the meter. The visit `f` reads the partner's literals that it touches
/// through the same meter, as the `_read` helpers below do, and answers false once the meter
/// stopped, which ends the visit false.
#[cfg(test)]
fn for_each_partner_at<S: Sink>(
    ix: &Index,
    st: &State,
    out: &S,
    meter: &Meter,
    a: Ex,
    u: u32,
    f: impl FnMut(&[Lit], &[Lit], Option<Lit>, bool) -> bool,
) -> bool {
    for_each_partner_at_mode(ix, st, out, meter, a, u, PartnerMode::Normal, f)
}

#[allow(clippy::too_many_arguments)]
fn for_each_partner_at_mode<S: Sink>(
    ix: &Index,
    st: &State,
    out: &S,
    meter: &Meter,
    a: Ex,
    u: u32,
    mode: PartnerMode,
    mut f: impl FnMut(&[Lit], &[Lit], Option<Lit>, bool) -> bool,
) -> bool {
    if a == TOP {
        return match mode {
            PartnerMode::DominatedOnly => true,
            PartnerMode::Normal
            | PartnerMode::UncutNonDom
            | PartnerMode::AnyLive
            | PartnerMode::NonDom => f(&[], &[], None, true),
        };
    }
    let Some(d) = dl(st) else {
        return true;
    };
    let dx = dix(ix);
    let inv = inv_of(ix, dx);
    let av = XLit::Atom(a, RTerm::C(u));
    let Some(l) = out.dl().lits.get(av, inv) else {
        return true;
    };
    for &i in d.store.by_xl.get(&l).into_iter().flatten() {
        if !meter.read(1, out) {
            return false;
        }
        let s = &d.store.clauses[i as usize];
        if d.store.is_dead(i as usize) {
            continue;
        }
        let allowed = match mode {
            PartnerMode::Normal => {
                if !s.gbody {
                    true
                } else {
                    let Some(dom) = super::dl_rules::has_dominated_local_head(
                        meter,
                        out,
                        ix,
                        dx,
                        &out.dl().lits,
                        av,
                        s.c.head(),
                        Some(l),
                    ) else {
                        return false;
                    };
                    dom
                }
            }
            PartnerMode::UncutNonDom => {
                if s.gbody {
                    false
                } else {
                    let Some(dom) = super::dl_rules::has_dominated_local_head(
                        meter,
                        out,
                        ix,
                        dx,
                        &out.dl().lits,
                        av,
                        s.c.head(),
                        Some(l),
                    ) else {
                        return false;
                    };
                    !dom
                }
            }
            PartnerMode::AnyLive => true,
            PartnerMode::DominatedOnly => {
                let Some(dom) = super::dl_rules::has_dominated_local_head(
                    meter,
                    out,
                    ix,
                    dx,
                    &out.dl().lits,
                    av,
                    s.c.head(),
                    Some(l),
                ) else {
                    return false;
                };
                dom
            }
            PartnerMode::NonDom => {
                let Some(dom) = super::dl_rules::has_dominated_local_head(
                    meter,
                    out,
                    ix,
                    dx,
                    &out.dl().lits,
                    av,
                    s.c.head(),
                    Some(l),
                ) else {
                    return false;
                };
                !dom
            }
        };
        if allowed && !f(s.c.body(), s.c.head(), Some(l), s.fact) {
            return false;
        }
    }
    true
}

/// Whether `a(u)` has at least one live stored partner carrying a dominated local head,
/// metered through `meter`. Returns `None` once a bounds check stops the meter.
fn has_dominated_partner_at<S: Sink>(
    ix: &Index,
    st: &State,
    out: &S,
    meter: &Meter,
    a: Ex,
    u: u32,
) -> Option<bool> {
    if a == TOP {
        return Some(false);
    }
    let Some(d) = dl(st) else {
        return Some(false);
    };
    let dx = dix(ix);
    let inv = inv_of(ix, dx);
    let av = XLit::Atom(a, RTerm::C(u));
    let Some(l) = out.dl().lits.get(av, inv) else {
        return Some(false);
    };
    for &i in d.store.by_xl.get(&l).into_iter().flatten() {
        if !meter.read(1, out) {
            return None;
        }
        let s = &d.store.clauses[i as usize];
        if d.store.is_dead(i as usize) {
            continue;
        }
        if super::dl_rules::has_dominated_local_head(
            meter,
            out,
            ix,
            dx,
            &out.dl().lits,
            av,
            s.c.head(),
            Some(l),
        )? {
            return Some(true);
        }
    }
    Some(false)
}

/// [`restricted_parts`], reading each literal it tests through `meter` in spans, `None`
/// once a check of the bounds stopped the meter.
#[allow(clippy::too_many_arguments)]
fn restricted_parts_read<S: Sink + ?Sized>(
    meter: &Meter,
    out: &S,
    lits: &super::dl_clause::Lits,
    inv: impl Fn(Role) -> Option<Role> + Copy,
    prem_body: &[Lit],
    part_body: &[Lit],
    prem_head: &[Lit],
    part_head: &[Lit],
    without: Option<Lit>,
    add: Option<Lit>,
) -> Option<bool> {
    if prem_body.is_empty() && part_body.is_empty() {
        return Some(false);
    }
    let g = |l: Lit| l.kind() == XL && no_xy(lits.view(l, inv));
    for x in [prem_body, part_body, prem_head] {
        if !meter.scan(x, out, |&l| g(l))? {
            return Some(false);
        }
    }
    if !meter.scan(part_head, out, |&l| Some(l) == without || g(l))? {
        return Some(false);
    }
    Some(add.is_none_or(g))
}

/// [`routable_unit_parts`], reading each head literal it tests through `meter` in spans,
/// `None` once a check of the bounds stopped the meter.
#[allow(clippy::too_many_arguments)]
fn routable_unit_parts_read<S: Sink + ?Sized>(
    meter: &Meter,
    out: &S,
    ix: &Index,
    st: &State,
    lits: &super::dl_clause::Lits,
    prem_body: &[Lit],
    part_body: &[Lit],
    prem_head: &[Lit],
    part_head: &[Lit],
    without: Option<Lit>,
    add: Option<Lit>,
) -> Option<bool> {
    if !prem_body.is_empty() || !part_body.is_empty() {
        return Some(false);
    }
    let Some(r) = dl(st).and_then(|x| x.root.as_deref()) else {
        return Some(false);
    };
    let inv = inv_of(ix, dix(ix));
    let mut unit_lit: Option<Lit> = None;
    // false when the literal makes the conclusion no routable unit
    let mut step = |l: Lit| -> bool {
        if l.kind() != XL {
            return false;
        }
        match lits.view(l, inv) {
            XLit::Atom(TOP, _) => false,
            XLit::Atom(BOTTOM, _) => true,
            _ => match unit_lit {
                None => {
                    unit_lit = Some(l);
                    true
                }
                Some(prev) => prev == l,
            },
        }
    };
    if !meter.scan(prem_head, out, |&l| step(l))?
        || !meter.scan(part_head, out, |&l| Some(l) == without || step(l))?
        || !add.is_none_or(&mut step)
    {
        return Some(false);
    }
    let Some(l) = unit_lit else {
        return Some(false);
    };
    let (ts, n) = terms_of(lits.view(l, inv));
    if n == 0 {
        return Some(false);
    }
    for &t in &ts[..n] {
        match t {
            RTerm::C(u) | RTerm::Fc(_, u) => {
                if !r.edged.contains(&u) {
                    return Some(false);
                }
            }
            RTerm::X | RTerm::Y | RTerm::Fx(_) => return Some(false),
        }
    }
    Some(true)
}

/// The literals of `part_head` other than `without`, read through `meter` in spans, `None`
/// once a check of the bounds stopped the meter.
fn head_extra_read<S: Sink + ?Sized>(
    meter: &Meter,
    out: &S,
    part_head: &[Lit],
    without: Option<Lit>,
) -> Option<usize> {
    let mut extra = 0usize;
    meter.scan(part_head, out, |&l| {
        extra += usize::from(Some(l) != without);
        true
    })?;
    Some(extra)
}

/// [`side_parts_bytes`], reading the partner's head through `meter` in spans: `None` once a
/// check of the bounds stopped the meter, and `Some(None)` on an overflow of the size.
pub(super) fn side_parts_bytes_read<S: Sink + ?Sized>(
    meter: &Meter,
    out: &S,
    prem: &Side,
    part_body: &[Lit],
    part_head: &[Lit],
    without: Option<Lit>,
    add: Option<Lit>,
) -> Option<Option<usize>> {
    let extra = head_extra_read(meter, out, part_head, without)?;
    Some((|| {
        let b_len = prem.0.len().checked_add(part_body.len())?;
        let h_len = prem
            .1
            .len()
            .checked_add(extra)?
            .checked_add(usize::from(add.is_some()))?;
        side_exact_bytes(b_len, h_len)
    })())
}

/// [`merge_parts`], copying and counting through `meter` in spans, with the same exact
/// capacities, `None` once a check of the bounds stopped the meter.
pub(super) fn merge_parts_read<S: Sink + ?Sized>(
    meter: &Meter,
    out: &S,
    prem: &Side,
    part_body: &[Lit],
    part_head: &[Lit],
    without: Option<Lit>,
    add: Option<Lit>,
) -> Option<Side> {
    let mut b = Vec::with_capacity(prem.0.len() + part_body.len());
    if !meter.extend(&mut b, &prem.0, out) || !meter.extend(&mut b, part_body, out) {
        return None;
    }
    let extra = head_extra_read(meter, out, part_head, without)?;
    let mut h = Vec::with_capacity(prem.1.len() + extra + usize::from(add.is_some()));
    if !meter.extend(&mut h, &prem.1, out) {
        return None;
    }
    meter.scan(part_head, out, |&l| {
        if Some(l) != without {
            h.push(l);
        }
        true
    })?;
    if let Some(a) = add {
        h.push(a);
    }
    Some((b, h))
}

/// Zero-allocation equivalent of [`restricted`] over borrowed `prem` and partner slices.
#[allow(clippy::too_many_arguments)]
pub(super) fn restricted_parts(
    lits: &super::dl_clause::Lits,
    inv: impl Fn(Role) -> Option<Role> + Copy,
    prem_body: &[Lit],
    part_body: &[Lit],
    prem_head: &[Lit],
    part_head: &[Lit],
    without: Option<Lit>,
    add: Option<Lit>,
) -> bool {
    if prem_body.is_empty() && part_body.is_empty() {
        return false;
    }
    prem_body
        .iter()
        .copied()
        .chain(part_body.iter().copied())
        .chain(prem_head.iter().copied())
        .chain(part_head.iter().copied().filter(|&l| Some(l) != without))
        .chain(add)
        .all(|l| l.kind() == XL && no_xy(lits.view(l, inv)))
}

/// Zero-allocation equivalent of [`routable_unit`] over borrowed `prem` and partner slices.
#[allow(clippy::too_many_arguments)]
pub(super) fn routable_unit_parts(
    ix: &Index,
    st: &State,
    lits: &super::dl_clause::Lits,
    prem_body: &[Lit],
    part_body: &[Lit],
    prem_head: &[Lit],
    part_head: &[Lit],
    without: Option<Lit>,
    add: Option<Lit>,
) -> bool {
    if !prem_body.is_empty() || !part_body.is_empty() {
        return false;
    }
    let Some(r) = dl(st).and_then(|x| x.root.as_deref()) else {
        return false;
    };
    let dx = dix(ix);
    let inv = inv_of(ix, dx);
    let mut unit_lit: Option<Lit> = None;
    for l in prem_head
        .iter()
        .copied()
        .chain(part_head.iter().copied().filter(|&l| Some(l) != without))
        .chain(add)
    {
        if l.kind() != XL {
            return false;
        }
        match lits.view(l, inv) {
            XLit::Atom(TOP, _) => return false,
            XLit::Atom(BOTTOM, _) => continue,
            _ => match unit_lit {
                None => unit_lit = Some(l),
                Some(prev) if prev == l => {}
                Some(_) => return false,
            },
        }
    }
    let Some(l) = unit_lit else {
        return false;
    };
    let (ts, n) = terms_of(lits.view(l, inv));
    if n == 0 {
        return false;
    }
    for &t in &ts[..n] {
        match t {
            RTerm::C(u) | RTerm::Fc(_, u) => {
                if !r.edged.contains(&u) {
                    return false;
                }
            }
            RTerm::X | RTerm::Y | RTerm::Fx(_) => return false,
        }
    }
    true
}

/// Streams a D1-suppressed conclusion directly into `w` from borrowed literal slices
/// without allocating intermediate `Side`, `Vec`, or `String` buffers.
#[allow(clippy::too_many_arguments)]
pub(super) fn write_shared_parts(
    mut w: impl std::io::Write,
    ix: &Index,
    st: &State,
    lits: &super::dl_clause::Lits,
    rule: &'static str,
    prem_body: &[Lit],
    part_body: &[Lit],
    prem_head: &[Lit],
    part_head: &[Lit],
    without: Option<Lit>,
    add: Option<Lit>,
) -> std::io::Result<()> {
    struct Body<'a>(&'a Index, &'a super::dl_clause::Lits, &'a [Lit], &'a [Lit]);
    impl std::fmt::Display for Body<'_> {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("[")?;
            let mut first = true;
            for l in self.2.iter().copied().chain(self.3.iter().copied()) {
                if !first {
                    f.write_str(", ")?;
                }
                first = false;
                super::dl_rules::write_lit(f, self.0, self.1, l)?;
            }
            f.write_str("]")
        }
    }
    struct Head<'a>(
        &'a Index,
        &'a super::dl_clause::Lits,
        &'a [Lit],
        &'a [Lit],
        Option<Lit>,
        Option<Lit>,
    );
    impl std::fmt::Display for Head<'_> {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("[")?;
            let mut first = true;
            for l in self
                .2
                .iter()
                .copied()
                .chain(self.3.iter().copied().filter(|&l| Some(l) != self.4))
                .chain(self.5)
            {
                if !first {
                    f.write_str(", ")?;
                }
                first = false;
                super::dl_rules::write_lit(f, self.0, self.1, l)?;
            }
            f.write_str("]")
        }
    }
    writeln!(
        w,
        "TR S {} {rule} {} -> {}",
        super::dl_rules::fmt_ctx(st, false),
        Body(ix, lits, prem_body, part_body),
        Head(ix, lits, prem_head, part_head, without, add),
    )
}

/// Logs a D1-suppressed conclusion lazily when `DLTRACE` is enabled without allocating
/// an intermediate `Side` or formatting scratch buffers.
#[allow(clippy::too_many_arguments)]
pub(super) fn trace_shared_parts(
    ix: &Index,
    st: &State,
    lits: &super::dl_clause::Lits,
    rule: &'static str,
    prem_body: &[Lit],
    part_body: &[Lit],
    prem_head: &[Lit],
    part_head: &[Lit],
    without: Option<Lit>,
    add: Option<Lit>,
) {
    #[cfg(test)]
    if super::dl_rules::test_trace_active() {
        let _ = write_shared_parts(
            std::io::sink(),
            ix,
            st,
            lits,
            rule,
            prem_body,
            part_body,
            prem_head,
            part_head,
            without,
            add,
        );
        return;
    }
    let _ = write_shared_parts(
        std::io::stderr().lock(),
        ix,
        st,
        lits,
        rule,
        prem_body,
        part_body,
        prem_head,
        part_head,
        without,
        add,
    );
}

/// Traverses live unselected partners of `partner_ex(u)` directly in store order without
/// allocating an intermediate partner buffer, pre-admitting `Found::one` growth and every
/// emitted `Side` buffer through `out` before allocation. Returns `false` on memory refusal
/// or overflow (marking `st` interrupted).
#[cfg(test)]
#[allow(clippy::too_many_arguments)]
pub(super) fn push_partners_admitted<S: Sink>(
    ix: &Index,
    st: &mut State,
    out: &mut Guard<'_, S>,
    partner_ex: Ex,
    u: u32,
    add_ex: Option<Ex>,
    check_fact: bool,
    prem: &Side,
    found: &mut Found,
) -> bool {
    push_partners_admitted_mode(
        ix,
        st,
        out,
        partner_ex,
        u,
        add_ex,
        check_fact,
        prem,
        PartnerMode::Normal,
        found,
    )
}

#[allow(clippy::too_many_arguments)]
fn push_partners_admitted_mode<S: Sink>(
    ix: &Index,
    st: &mut State,
    out: &mut Guard<'_, S>,
    partner_ex: Ex,
    u: u32,
    add_ex: Option<Ex>,
    check_fact: bool,
    prem: &Side,
    mode: PartnerMode,
    found: &mut Found,
) -> bool {
    let dx = dix(ix);
    let inv = inv_of(ix, dx);
    let meter = Meter::checks();
    let mut any_partner = false;
    if !for_each_partner_at_mode(ix, st, out, &meter, partner_ex, u, mode, |_, _, _, _| {
        any_partner = true;
        true
    }) {
        mark_interrupted(st);
        return false;
    }
    if !any_partner {
        return true;
    }
    let add_lit = match add_ex {
        Some(k) => {
            let Some(l) = atom_admitted(ix, out, k, u) else {
                mark_interrupted(st);
                return false;
            };
            Some(l)
        }
        None => None,
    };
    let given_fact = check_fact && dl(st).is_some_and(|x| x.given_fact);
    let mut add_count = 0usize;
    let mut side_bytes = 0usize;
    let mut overflow = false;
    let go = for_each_partner_at_mode(
        ix,
        st,
        out,
        &meter,
        partner_ex,
        u,
        mode,
        |pb, ph, without, fact| {
            if overflow {
                return true;
            }
            let o: &Guard<'_, S> = out;
            let lits = &o.dl().lits;
            let r = &meter;
            match restricted_parts_read(r, o, lits, inv, &prem.0, pb, &prem.1, ph, without, add_lit)
            {
                None => return false,
                Some(true) => return true,
                Some(false) => {}
            }
            if given_fact && fact {
                match routable_unit_parts_read(
                    r, o, ix, st, lits, &prem.0, pb, &prem.1, ph, without, add_lit,
                ) {
                    None => return false,
                    Some(true) => {
                        if super::dl_rules::tracing() {
                            trace_shared_parts(
                                ix, st, lits, found.rule, &prem.0, pb, &prem.1, ph, without,
                                add_lit,
                            );
                        }
                        return true;
                    }
                    Some(false) => {}
                }
            }
            let Some(b) = side_parts_bytes_read(r, o, prem, pb, ph, without, add_lit) else {
                return false;
            };
            let Some(bytes) = b.and_then(|b| side_bytes.checked_add(b)) else {
                overflow = true;
                return true;
            };
            let Some(next_count) = add_count.checked_add(1) else {
                overflow = true;
                return true;
            };
            add_count = next_count;
            side_bytes = bytes;
            true
        },
    );
    if !go {
        mark_interrupted(st);
        return false;
    }
    if overflow {
        out.speculative_overflow();
        mark_interrupted(st);
        return false;
    }
    if add_count == 0 {
        return true;
    }
    if !found.reserve_one_admitted(add_count, side_bytes, out) {
        mark_interrupted(st);
        return false;
    }
    let go = for_each_partner_at_mode(
        ix,
        st,
        out,
        &meter,
        partner_ex,
        u,
        mode,
        |pb, ph, without, fact| {
            let o: &Guard<'_, S> = out;
            let lits = &o.dl().lits;
            let r = &meter;
            match restricted_parts_read(r, o, lits, inv, &prem.0, pb, &prem.1, ph, without, add_lit)
            {
                None => return false,
                Some(true) => return true,
                Some(false) => {}
            }
            if given_fact && fact {
                match routable_unit_parts_read(
                    r, o, ix, st, lits, &prem.0, pb, &prem.1, ph, without, add_lit,
                ) {
                    None => return false,
                    Some(true) => return true,
                    Some(false) => {}
                }
            }
            let Some(m) = merge_parts_read(r, o, prem, pb, ph, without, add_lit) else {
                return false;
            };
            found.push(m);
            true
        },
    );
    out.release_to(found.held_bytes());
    if !go {
        mark_interrupted(st);
    }
    go
}

/// Whether `a(u)` has a certified empty-body root-unit premise in `st` (including implicit
/// `owl:Thing`), without interning any new literal in `Lits`. Each index entry it reads is
/// a read of `meter`, and a check that stops the meter answers false.
fn has_fact_at<S: Sink>(ix: &Index, st: &State, out: &S, meter: &Meter, a: Ex, u: u32) -> bool {
    if a == TOP {
        return true;
    }
    let Some(d) = dl(st) else {
        return false;
    };
    let inv = inv_of(ix, dix(ix));
    let Some(l) = out.dl().lits.get(XLit::Atom(a, RTerm::C(u)), inv) else {
        return false;
    };
    for &i in d.store.by_xl.get(&l).into_iter().flatten() {
        if !meter.read(1, out) {
            return false;
        }
        let s = &d.store.clauses[i as usize];
        if !d.store.is_dead(i as usize) && !s.gbody && s.fact {
            return true;
        }
    }
    false
}

/// Whether `c` is a non-tautological empty-body normalized unit whose single head literal
/// mentions only constants or successor terms of constants (`C` or `Fc`, explicitly
/// excluding `X`, `Y` and `Fx`) and every such constant is registered with the root in
/// `r.edged`. Zero heap allocation.
fn routable_unit(ix: &Index, st: &State, lits: &super::dl_clause::Lits, c: &Side) -> bool {
    if !c.0.is_empty() {
        return false;
    }
    let Some(r) = dl(st).and_then(|x| x.root.as_deref()) else {
        return false;
    };
    let dx = dix(ix);
    let inv = inv_of(ix, dx);
    let mut unit_lit: Option<Lit> = None;
    for &l in &c.1 {
        if l.kind() != XL {
            return false;
        }
        match lits.view(l, inv) {
            XLit::Atom(TOP, _) => return false,
            XLit::Atom(BOTTOM, _) => continue,
            _ => match unit_lit {
                None => unit_lit = Some(l),
                Some(prev) if prev == l => {}
                Some(_) => return false,
            },
        }
    }
    let Some(l) = unit_lit else {
        return false;
    };
    let (ts, n) = terms_of(lits.view(l, inv));
    if n == 0 {
        return false;
    }
    for &t in &ts[..n] {
        match t {
            RTerm::C(u) | RTerm::Fc(_, u) => {
                if !r.edged.contains(&u) {
                    return false;
                }
            }
            RTerm::X | RTerm::Y | RTerm::Fx(_) => return false,
        }
    }
    true
}

/// Whether a ground inference's conclusion `c` in a non-root context is already derived by
/// the root and delivered as a root unit: both the processed premise (`given_fact`) and the
/// partner (`partner_fact`) are certified root units, and `c` normalizes to an empty-body
/// ground unit over constants this context registered for.
pub(super) fn shared(
    ix: &Index,
    st: &State,
    lits: &super::dl_clause::Lits,
    partner_fact: bool,
    c: &Side,
) -> bool {
    partner_fact && dl(st).is_some_and(|x| x.given_fact) && routable_unit(ix, st, lits, c)
}

/// Logs a D1-suppressed conclusion lazily when `DLTRACE` is enabled without heap scratch.
pub(super) fn trace_shared(
    ix: &Index,
    st: &State,
    lits: &super::dl_clause::Lits,
    rule: &'static str,
    c: &Side,
) {
    trace_shared_parts(ix, st, lits, rule, &c.0, &[], &c.1, &[], None, None);
}

/// Pre-admits and pushes the conclusion formed by `(prem, pb, ph, without, add)` into
/// `found` through `out`, checking `restricted_parts` and D1 `routable_unit_parts` without
/// allocating the `Side` first. Returns `false` on memory refusal or overflow.
#[allow(clippy::too_many_arguments)]
fn put_with_fact_parts_admitted<S: Sink>(
    ix: &Index,
    st: &State,
    out: &mut Guard<'_, S>,
    found: &mut Found,
    ground: bool,
    fact: bool,
    prem: &Side,
    pb: &[Lit],
    ph: &[Lit],
    without: Option<Lit>,
    add: Option<Lit>,
) -> bool {
    let inv = inv_of(ix, dix(ix));
    let lits = &out.dl().lits;
    if ground && restricted_parts(lits, inv, &prem.0, pb, &prem.1, ph, without, add) {
        return true;
    }
    if ground
        && fact
        && dl(st).is_some_and(|x| x.given_fact)
        && routable_unit_parts(ix, st, lits, &prem.0, pb, &prem.1, ph, without, add)
    {
        if super::dl_rules::tracing() {
            trace_shared_parts(
                ix, st, lits, found.rule, &prem.0, pb, &prem.1, ph, without, add,
            );
        }
        return true;
    }
    let Some(bytes) = side_parts_bytes(prem, pb, ph, without, add) else {
        out.speculative_overflow();
        return false;
    };
    found.push_admitted(bytes, || merge_parts(prem, pb, ph, without, add), out)
}

/// Defers a unary ground implication `H(v) → G(u)` when a live marker for `G(u)`
/// already supplies the local universal premise. The implication stays available for
/// ground discharge and Pred. A successor term of a constant cannot be discharged by
/// Join. A marker that a denial subsumed supplies no premise.
fn defer_ground_holder<S: Sink>(
    ix: &Index,
    st: &State,
    out: &S,
    pivot: Lit,
    body: &[Lit],
) -> Option<bool> {
    let &[condition] = body else {
        return Some(false);
    };
    let Some(d) = dl(st) else {
        return Some(false);
    };
    if out.dl().mrepair & MREPAIR_ON == 0
        || condition == pivot
        || condition.kind() != XL
        || pivot.kind() != XL
        || !d
            .root
            .as_ref()
            .is_some_and(|r| r.gmarks.contains(&pivot.xid()))
        || !ground_trigger(out.dl().lits.view(condition, inv_of(ix, dix(ix))))
    {
        return Some(false);
    }
    let meter = Meter::checks();
    for &id in d.store.by_xl.get(&pivot).into_iter().flatten() {
        if !meter.read(1, out) {
            return None;
        }
        let s = &d.store.clauses[id as usize];
        if !d.store.is_dead(id as usize) && is_marker(&s.c) {
            return Some(true);
        }
    }
    Some(false)
}

/// Hyper on a new premise `prem` of `d(u)`: the ontology clauses with d in the body, with
/// their x bound to u. A conclusion is a ground inference's unless it holds x or y. A
/// premise cut by `gbody` (including a marker) takes only the universals over the role
/// atoms from u that are local to the context ([`super::dl_rules::local`]).
#[allow(clippy::too_many_arguments)]
pub(super) fn hyper_at<S: Sink>(
    ix: &Index,
    st: &mut State,
    out: &mut Guard<'_, S>,
    d: Ex,
    u: u32,
    prem: &Side,
    found: &mut Found,
    gbody: bool,
) -> bool {
    found.rule = "hyperc";
    let dx = dix(ix);
    let raw_gbody = gbody;
    let head_meter = Meter::checks();
    let Some(prem_dom) = super::dl_rules::has_dominated_local_head(
        &head_meter,
        &*out,
        ix,
        dx,
        &out.dl().lits,
        XLit::Atom(d, RTerm::C(u)),
        &prem.1,
        None,
    ) else {
        mark_interrupted(st);
        return false;
    };
    let cut_prem = raw_gbody && !prem_dom;
    let h = ix.head(d);
    if !cut_prem {
        match h.node {
            Node::Conj(a, b) => {
                let Some(la) = atom_admitted(ix, out, a, u) else {
                    mark_interrupted(st);
                    return false;
                };
                let Some(lb) = atom_admitted(ix, out, b, u) else {
                    mark_interrupted(st);
                    return false;
                };
                if !put_with_fact_parts_admitted(
                    ix,
                    st,
                    out,
                    found,
                    true,
                    true,
                    prem,
                    &[],
                    &[],
                    None,
                    Some(la),
                ) || !put_with_fact_parts_admitted(
                    ix,
                    st,
                    out,
                    found,
                    true,
                    true,
                    prem,
                    &[],
                    &[],
                    None,
                    Some(lb),
                ) {
                    mark_interrupted(st);
                    return false;
                }
            }
            // The link that introduced this negative-only existential already
            // supplies a witness, also when x has been instantiated at a constant.
            Node::Exist(..) if !h.pos && super::dl_rules::negative_exist_inert() => {}
            Node::Exist(r, _) => {
                let f = match super::dl_rules::into_nominal(ix, d) {
                    Some((_, v)) => RTerm::C(v),
                    None => RTerm::Fc(d, u),
                };
                for xl in [XLit::Role(r, RTerm::C(u), f), XLit::Atom(h.succ, f)] {
                    let Some(made) = lit_admitted(ix, out, xl) else {
                        mark_interrupted(st);
                        return false;
                    };
                    if let Made::Lit(l) = made
                        && !put_with_fact_parts_admitted(
                            ix,
                            st,
                            out,
                            found,
                            true,
                            true,
                            prem,
                            &[],
                            &[],
                            None,
                            Some(l),
                        )
                    {
                        mark_interrupted(st);
                        return false;
                    }
                }
            }
            // N_v(x) → x ≈ v
            Node::Nominal(v) if v != u => {
                let Some(made) = lit_admitted(ix, out, XLit::Eq(RTerm::C(v), RTerm::C(u))) else {
                    mark_interrupted(st);
                    return false;
                };
                if let Made::Lit(l) = made
                    && !put_with_fact_parts_admitted(
                        ix,
                        st,
                        out,
                        found,
                        true,
                        true,
                        prem,
                        &[],
                        &[],
                        None,
                        Some(l),
                    )
                {
                    mark_interrupted(st);
                    return false;
                }
            }
            _ => {}
        }
        // M(x) → f_i(x) ≉ f_j(x) of a minimum's holder
        if let Some(es) = dx.ne_of.get(&d) {
            for (i, &a) in es.iter().enumerate() {
                for &b in &es[i + 1..] {
                    let Some(made) =
                        lit_admitted(ix, out, XLit::Ne(RTerm::Fc(a, u), RTerm::Fc(b, u)))
                    else {
                        mark_interrupted(st);
                        return false;
                    };
                    if let Made::Lit(n) = made
                        && !put_with_fact_parts_admitted(
                            ix,
                            st,
                            out,
                            found,
                            true,
                            true,
                            prem,
                            &[],
                            &[],
                            None,
                            Some(n),
                        )
                    {
                        mark_interrupted(st);
                        return false;
                    }
                }
            }
        }
        let meter = Meter::checks();
        for &t in ix.told_of(h) {
            if !meter.read(1, &*out) {
                mark_interrupted(st);
                return false;
            }
            if dx.is_top_pure_univ(t) {
                continue;
            }
            let Some(lt) = atom_admitted(ix, out, t, u) else {
                mark_interrupted(st);
                return false;
            };
            if !put_with_fact_parts_admitted(
                ix,
                st,
                out,
                found,
                true,
                true,
                prem,
                &[],
                &[],
                None,
                Some(lt),
            ) {
                mark_interrupted(st);
                return false;
            }
        }
    }
    let binary_mode = if prem_dom {
        PartnerMode::AnyLive
    } else if cut_prem {
        PartnerMode::DominatedOnly
    } else {
        PartnerMode::Normal
    };
    for &(p, k) in ix.conj_of(h) {
        if !push_partners_admitted_mode(ix, st, out, p, u, Some(k), true, prem, binary_mode, found)
        {
            return false;
        }
    }
    for &set in ix.disjoint_of(h) {
        for &m in &dx.sets[set as usize] {
            if m != d
                && !push_partners_admitted_mode(
                    ix,
                    st,
                    out,
                    m,
                    u,
                    None,
                    false,
                    prem,
                    binary_mode,
                    found,
                )
            {
                return false;
            }
        }
    }
    if let Some(ids) = dx.by_body.get(&d) {
        let meter = Meter::checks();
        let mut present = [0u32; super::dl_absorb::PRESENT];
        // the guarded rows of the atom whose partner has a premise at the constant, when
        // the atom has a directory and one dispatch can merge them. The reads of the
        // lookup and of the merge are charged to the work bound on a meter of their own,
        // and the rows' handler keeps the meter that only checks the bounds.
        let mut narrowed = None;
        let probes = dx.guard_probes(super::dl_absorb::GROUND);
        if probes > 0 {
            let lookup = Meter::new(super::dl_rules::Bill::Guard);
            // the search of the directory's atoms counts before the lookup makes it,
            // whether or not the atom has a directory
            if !lookup.read_mut(probes, out) {
                super::dl_rules::finish_guard_meter(lookup, out);
                mark_interrupted(st);
                return false;
            }
            let partners = dx.guard_view(super::dl_absorb::GROUND, d).map(|view| {
                let n = present_partners_at(ix, st, out, &lookup, &view, u, &mut present);
                (view, n)
            });
            match partners {
                // a check of the bounds stopped the lookup, as it stops a row's handler
                Some((_, None)) => {
                    super::dl_rules::finish_guard_meter(lookup, out);
                    mark_interrupted(st);
                    return false;
                }
                Some((view, Some(n))) if n <= present.len() && n < view.len() => {
                    narrowed = Some((view, n, lookup));
                }
                // the atom has no directory, the constant holds every partner, or more
                // than one dispatch merges
                _ => {
                    if !super::dl_rules::finish_guard_meter(lookup, out) {
                        mark_interrupted(st);
                        return false;
                    }
                }
            }
        }
        let done = match narrowed {
            Some((view, n, lookup)) => {
                let mut merge = view.merging(&present[..n]);
                let mut done = true;
                loop {
                    // the heads that the step compares count before it reads them
                    if !lookup.read_mut(merge.reads(), out) {
                        done = false;
                        break;
                    }
                    let Some(id) = merge.step() else {
                        break;
                    };
                    if !super::dl_rules::with_hyper_rows(
                        ix,
                        st,
                        std::slice::from_ref(&id),
                        d,
                        Some(u),
                        found,
                        out,
                        |st, out, found, body, head| {
                            hyper_row_at(
                                ix, st, out, d, u, prem, found, cut_prem, prem_dom, body, head,
                                &meter,
                            )
                        },
                    ) {
                        done = false;
                        break;
                    }
                }
                #[cfg(debug_assertions)]
                if done {
                    same_present_at(ix, st, out, &view, u, &present[..n]);
                }
                super::dl_rules::finish_guard_meter(lookup, out) && done
            }
            None => super::dl_rules::with_hyper_rows(
                ix,
                st,
                ids,
                d,
                Some(u),
                found,
                out,
                |st, out, found, body, head| {
                    hyper_row_at(
                        ix, st, out, d, u, prem, found, cut_prem, prem_dom, body, head, &meter,
                    )
                },
            ),
        };
        if !done {
            mark_interrupted(st);
            return false;
        }
    }
    if cut_prem
        && prem.1.is_empty()
        && let Some(l) = out
            .dl()
            .lits
            .get(XLit::Atom(d, RTerm::C(u)), inv_of(ix, dx))
    {
        match defer_ground_holder(ix, st, &*out, l, &prem.0) {
            Some(true) => return true,
            Some(false) => {}
            None => return false,
        }
    }
    hyper_roles(ix, st, out, d, u, prem, found, raw_gbody)
}

/// The groups of `view` whose partner has a premise at the constant `u`, written to
/// `present` in no particular order, and their number, which is one more than the room of
/// `present` as soon as the constant holds more. `None` once a check of the bounds stopped
/// the lookup.
///
/// A partner has a premise when its literal at `u` is interned and the store holds a live
/// clause with that maximal literal. Every lookup that [`hyper_row_at`] makes for a body
/// atom, [`has_fact_at`] and [`for_each_partner_at_mode`] in each of its modes, reads a
/// subset of those clauses, so a row whose partner fails the test has an empty body
/// position and gives nothing.
///
/// A view with many more groups than the store has processed clauses over `u` is read
/// from the constant's side, through the store's index of clauses by term. Any other view
/// is read from its own side, with one probe of the store for each group. A debug build
/// checks that the two sides find the same groups. The reads of the side taken go to
/// `meter`, which charges them as its bill says, and the debug build's second lookup
/// charges nothing.
fn present_partners_at<S: Sink>(
    ix: &Index,
    st: &State,
    out: &mut S,
    meter: &Meter,
    view: &super::dl_absorb::View<'_>,
    u: u32,
    present: &mut [u32; super::dl_absorb::PRESENT],
) -> Option<usize> {
    let Some(d) = dl(st) else {
        return Some(0);
    };
    #[cfg(test)]
    if dix(ix).absorb & super::dl_absorb::ONE_WAY != 0 {
        // the unsound variant that the tests must tell apart from this lookup
        return Some(0);
    }
    let held = d
        .store
        .terms
        .as_deref()
        .and_then(|t| t.any.get(&RTerm::C(u)));
    let from_constant = held.is_some_and(|list| view.len() / 4 > list.len());
    #[cfg(test)]
    let from_constant = {
        use super::dl_absorb::{FROM_CONTEXT, FROM_VIEW};
        match dix(ix).absorb & (FROM_VIEW | FROM_CONTEXT) {
            FROM_VIEW => false,
            FROM_CONTEXT => held.is_some(),
            _ => from_constant,
        }
    };
    let Some(list) = held.filter(|_| from_constant) else {
        return present_from_view_at(ix, d, out, meter, view, u, present);
    };
    let n = present_from_constant_at(ix, d, out, meter, view, u, list, present)?;
    #[cfg(debug_assertions)]
    {
        let check = Meter::checks();
        let mut other = [0u32; super::dl_absorb::PRESENT];
        if let Some(m) = present_from_view_at(ix, d, out, &check, view, u, &mut other) {
            let room = present.len();
            debug_assert!(
                (n > room && m > room)
                    || super::dl_absorb::same_groups(
                        &present[..n.min(room)],
                        &other[..m.min(room)]
                    ),
                "the two sides of the ground lookup differ at constant {u}: {:?} against {:?}",
                &present[..n.min(room)],
                &other[..m.min(room)]
            );
        }
    }
    Some(n)
}

/// A debug build's check that a ground dispatch left the premises of the partners at the
/// constant as the lookup found them. The rows are chosen before the first of them runs,
/// so a premise that a row's handler added to the store would be one the plain posting
/// reads and the dispatch does not. The check charges nothing and compares on the stack.
#[cfg(debug_assertions)]
fn same_present_at<S: Sink>(
    ix: &Index,
    st: &State,
    out: &mut S,
    view: &super::dl_absorb::View<'_>,
    u: u32,
    before: &[u32],
) {
    #[cfg(test)]
    if dix(ix).absorb & super::dl_absorb::ONE_WAY != 0 {
        return;
    }
    let Some(d) = dl(st) else {
        return;
    };
    let mut after = [0u32; super::dl_absorb::PRESENT];
    let Some(m) = present_from_view_at(ix, d, out, &Meter::checks(), view, u, &mut after) else {
        return;
    };
    debug_assert!(
        m <= after.len() && super::dl_absorb::same_groups(before, &after[..m.min(after.len())]),
        "a ground dispatch changed the partners held at constant {u}: {before:?} became {:?}",
        &after[..m.min(after.len())]
    );
}

/// [`present_partners_at`] from the directory's side: one probe of the interned literals
/// and of the store for each group.
fn present_from_view_at<S: Sink>(
    ix: &Index,
    d: &DlSt,
    out: &mut S,
    meter: &Meter,
    view: &super::dl_absorb::View<'_>,
    u: u32,
    present: &mut [u32; super::dl_absorb::PRESENT],
) -> Option<usize> {
    let mut n = 0usize;
    let inv = inv_of(ix, dix(ix));
    for g in 0..view.len() {
        if !meter.read_mut(1, out) {
            return None;
        }
        let Some(l) = out
            .dl()
            .lits
            .get(XLit::Atom(view.partner(g), RTerm::C(u)), inv)
        else {
            continue;
        };
        let mut live = false;
        for &i in d.store.by_xl.get(&l).into_iter().flatten() {
            if !meter.read_mut(1, out) {
                return None;
            }
            if !d.store.is_dead(i as usize) {
                live = true;
                break;
            }
        }
        if live {
            if n < present.len() {
                present[n] = g as u32;
            }
            n += 1;
            if n > present.len() {
                return Some(n);
            }
        }
    }
    Some(n)
}

/// [`present_partners_at`] from the constant's side: `list` is the store's processed
/// clauses with a maximal literal over a term of `u`, which holds every clause that the
/// store indexes under a maximal atom at `u`, and each live one gives the group of each
/// such atom.
#[allow(clippy::too_many_arguments)]
fn present_from_constant_at<S: Sink>(
    ix: &Index,
    d: &DlSt,
    out: &mut S,
    meter: &Meter,
    view: &super::dl_absorb::View<'_>,
    u: u32,
    list: &[u32],
    present: &mut [u32; super::dl_absorb::PRESENT],
) -> Option<usize> {
    let mut n = 0usize;
    let inv = inv_of(ix, dix(ix));
    for &i in list {
        if !meter.read_mut(1, out) {
            return None;
        }
        if d.store.is_dead(i as usize) {
            continue;
        }
        for l in d.store.maxes(i) {
            if !meter.read_mut(1, out) {
                return None;
            }
            let XLit::Atom(a, RTerm::C(v)) = out.dl().lits.view(l, inv) else {
                continue;
            };
            if v != u {
                continue;
            }
            // the search of the view counts the entries of the directory that it reads
            if !meter.read_mut(view.probes(), out) {
                return None;
            }
            let Some(g) = view.find(a) else {
                continue;
            };
            // several clauses can have the atom as a maximal literal
            if present[..n.min(present.len())].contains(&(g as u32)) {
                continue;
            }
            if n < present.len() {
                present[n] = g as u32;
            }
            n += 1;
            if n > present.len() {
                return Some(n);
            }
        }
    }
    Some(n)
}

#[allow(clippy::too_many_arguments)]
fn hyper_row_at<S: Sink>(
    ix: &Index,
    st: &mut State,
    out: &mut Guard<'_, S>,
    d: Ex,
    u: u32,
    prem: &Side,
    found: &mut Found,
    cut_prem: bool,
    prem_dom: bool,
    body: &[Ex],
    head: &[Ex],
    meter: &Meter,
) -> bool {
    let dx = dix(ix);
    {
        let given = dl(st).is_some_and(|x| x.given_fact);
        let empty_side = unit();
        let emit_product = |body: &[Ex],
                            head: &[Ex],
                            st: &mut State,
                            out: &mut Guard<'_, S>,
                            found: &mut Found,
                            pos_mode: &dyn Fn(usize) -> PartnerMode|
         -> bool {
            let Some(mut lists_bytes) = body.len().checked_mul(std::mem::size_of::<Vec<Side>>())
            else {
                out.speculative_overflow();
                mark_interrupted(st);
                return false;
            };
            let mut empty_pos = false;
            let mut max_list_len = 0usize;
            let mut overflow = false;
            for (idx, &a) in body.iter().enumerate() {
                if !meter.read(1, out) {
                    mark_interrupted(st);
                    return false;
                }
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
                    let mode = pos_mode(idx);
                    let go = for_each_partner_at_mode(
                        ix,
                        st,
                        out,
                        meter,
                        a,
                        u,
                        mode,
                        |pb, ph, without, _| {
                            if overflow {
                                return true;
                            }
                            let Some(b) = side_parts_bytes_read(
                                meter,
                                out,
                                &empty_side,
                                pb,
                                ph,
                                without,
                                None,
                            ) else {
                                return false;
                            };
                            let Some(sb) = b.and_then(|b| sides_bytes.checked_add(b)) else {
                                overflow = true;
                                return true;
                            };
                            let Some(nc) = count.checked_add(1) else {
                                overflow = true;
                                return true;
                            };
                            count = nc;
                            sides_bytes = sb;
                            true
                        },
                    );
                    if !go {
                        mark_interrupted(st);
                        return false;
                    }
                    if overflow {
                        break;
                    }
                }
                if count == 0 {
                    empty_pos = true;
                    break;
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
                out.speculative_overflow();
                mark_interrupted(st);
                return false;
            }
            if empty_pos {
                return true;
            }
            let Some(base_bytes) = side_exact_bytes(0, head.len()) else {
                out.speculative_overflow();
                mark_interrupted(st);
                return false;
            };
            let Some(prod_bytes) = lists_bytes.checked_add(base_bytes) else {
                out.speculative_overflow();
                mark_interrupted(st);
                return false;
            };
            let prune_scratch = if max_list_len < 2 {
                0
            } else {
                let Some(ps) = max_list_len.checked_mul(PRUNE_SCRATCH_ELEM) else {
                    out.speculative_overflow();
                    mark_interrupted(st);
                    return false;
                };
                ps
            };
            if !found.reserve_prod_admitted(prod_bytes, prune_scratch, 0, out) {
                mark_interrupted(st);
                return false;
            }
            let mut h_lits = Vec::with_capacity(head.len());
            for &a in head.iter() {
                let Some(la) = atom_admitted(ix, out, a, u) else {
                    drop(h_lits);
                    out.release_to(found.held_bytes());
                    mark_interrupted(st);
                    return false;
                };
                h_lits.push(la);
            }
            // the build reads each body position and copies the fixed premise in spans
            // through the meter of the sizing, as it reads each partner it copies
            let mut lists = Vec::with_capacity(body.len());
            for (idx, &a) in body.iter().enumerate() {
                if !meter.read(1, out) {
                    drop((lists, h_lits));
                    out.release_to(found.held_bytes());
                    mark_interrupted(st);
                    return false;
                }
                if a == d {
                    let mut pb = Vec::with_capacity(prem.0.len());
                    let mut ph = Vec::with_capacity(prem.1.len());
                    if !meter.extend(&mut pb, &prem.0, &*out)
                        || !meter.extend(&mut ph, &prem.1, &*out)
                    {
                        drop((pb, ph, lists, h_lits));
                        out.release_to(found.held_bytes());
                        mark_interrupted(st);
                        return false;
                    }
                    lists.push(vec![(pb, ph)]);
                } else {
                    let mode = pos_mode(idx);
                    let mut count = 0usize;
                    let mut v = Vec::new();
                    let go =
                        for_each_partner_at_mode(ix, st, out, meter, a, u, mode, |_, _, _, _| {
                            count += 1;
                            true
                        }) && {
                            v.reserve_exact(count);
                            for_each_partner_at_mode(
                                ix,
                                st,
                                out,
                                meter,
                                a,
                                u,
                                mode,
                                |pb, ph, without, _| {
                                    let Some(m) = merge_parts_read(
                                        meter,
                                        out,
                                        &empty_side,
                                        pb,
                                        ph,
                                        without,
                                        None,
                                    ) else {
                                        return false;
                                    };
                                    v.push(m);
                                    true
                                },
                            )
                        };
                    if !go {
                        drop((v, lists, h_lits));
                        out.release_to(found.held_bytes());
                        mark_interrupted(st);
                        return false;
                    }
                    lists.push(v);
                }
            }
            let base: Side = (Vec::new(), h_lits);
            debug_assert_eq!(
                super::dl_rules::prod_inner_bytes(lists.capacity(), &lists, &base),
                prod_bytes
            );
            found.ground_products_in(lists, base, &out.dl().lits, inv_of(ix, dx));
            out.release_to(found.held_bytes());
            true
        };
        if cut_prem && body.len() <= 1 {
            return true;
        }
        // Unit-only specialization: every certified root unit (including implicit TOP)
        // has the empty residual, which subsumes every alternative at its position.
        // If every body position has such a witness, pruning leaves only `base`, which
        // we suppress iff `base` itself passes D1, avoiding any mask allocation.
        let all_facts = given
            && body
                .iter()
                .all(|&a| meter.read(1, out) && (a == d || has_fact_at(ix, st, out, meter, a, u)));
        if meter.stopped() {
            mark_interrupted(st);
            return false;
        }
        if all_facts {
            if head.len() == 1 {
                let Some(l0) = atom_admitted(ix, out, head[0], u) else {
                    mark_interrupted(st);
                    return false;
                };
                if !put_with_fact_parts_admitted(
                    ix,
                    st,
                    out,
                    found,
                    true,
                    true,
                    &empty_side,
                    &[],
                    &[],
                    None,
                    Some(l0),
                ) {
                    mark_interrupted(st);
                    return false;
                }
            } else {
                let Some(side_bytes) = side_exact_bytes(0, head.len()) else {
                    out.speculative_overflow();
                    mark_interrupted(st);
                    return false;
                };
                if !found.reserve_one_admitted(1, side_bytes, out) {
                    mark_interrupted(st);
                    return false;
                }
                let mut h_lits = Vec::with_capacity(head.len());
                for &a in head.iter() {
                    let Some(la) = atom_admitted(ix, out, a, u) else {
                        drop(h_lits);
                        out.release_to(found.held_bytes());
                        mark_interrupted(st);
                        return false;
                    };
                    h_lits.push(la);
                }
                let base: Side = (Vec::new(), h_lits);
                if !restricted(&out.dl().lits, inv_of(ix, dx), &base) {
                    if shared(ix, st, &out.dl().lits, true, &base) {
                        if super::dl_rules::tracing() {
                            trace_shared(ix, st, &out.dl().lits, found.rule, &base);
                        }
                    } else {
                        found.push(base);
                    }
                }
                out.release_to(found.held_bytes());
            }
            return true;
        }
        if prem_dom {
            if !emit_product(body, head, st, out, found, &|_| PartnerMode::AnyLive) {
                return false;
            }
        } else if body.len() <= 2 {
            let mode = if cut_prem {
                PartnerMode::DominatedOnly
            } else {
                PartnerMode::Normal
            };
            if !emit_product(body, head, st, out, found, &|_| mode) {
                return false;
            }
        } else {
            // Enforce per-alternative domination for 3+-body rules: admit uncut
            // non-dominated tuples when `!cut_prem`, plus strictly disjoint
            // per-position dominated products where `dom_pos` forces a dominated
            // partner, earlier positions take `!dom`, and later positions take any
            // live partner.
            if !cut_prem && !emit_product(body, head, st, out, found, &|_| PartnerMode::UncutNonDom)
            {
                return false;
            }
            for (dom_pos, &dom_a) in body.iter().enumerate() {
                if !meter.read(1, out) {
                    mark_interrupted(st);
                    return false;
                }
                if dom_a == d {
                    continue;
                }
                let Some(has_dom) = has_dominated_partner_at(ix, st, &*out, meter, dom_a, u) else {
                    mark_interrupted(st);
                    return false;
                };
                if has_dom
                    && !emit_product(body, head, st, out, found, &|idx| {
                        if idx == dom_pos {
                            PartnerMode::DominatedOnly
                        } else if idx < dom_pos {
                            PartnerMode::NonDom
                        } else {
                            PartnerMode::AnyLive
                        }
                    })
                {
                    return false;
                }
            }
        }
    }
    true
}

/// The universals `d(u)` stands for, over the role atoms from u in the context. A role atom
/// whose other end is a constant or a successor term of one makes a ground inference, which
/// takes no `gbody`-cut premise, and any other is local and takes every premise.
#[allow(clippy::too_many_arguments)]
fn hyper_roles<S: Sink>(
    ix: &Index,
    st: &mut State,
    out: &mut Guard<'_, S>,
    d: Ex,
    u: u32,
    prem: &Side,
    found: &mut Found,
    gbody: bool,
) -> bool {
    found.rule = "hyperr";
    let dx = dix(ix);
    let mut has_any = false;
    for_each_all(ix, d, |_, _| {
        has_any = true;
        false
    });
    if !has_any {
        return true;
    }
    let inv = inv_of(ix, dx);
    let meter = Meter::checks();
    let Some(prem_dom) = super::dl_rules::has_dominated_local_head(
        &meter,
        &*out,
        ix,
        dx,
        &out.dl().lits,
        XLit::Atom(d, RTerm::C(u)),
        &prem.1,
        None,
    ) else {
        mark_interrupted(st);
        return false;
    };
    let mut failed = false;
    if let Some(x) = dl(st)
        && let Some(r) = x.root.as_deref()
    {
        'outer: for &i in r.roles_of.get(&u).into_iter().flatten() {
            if !meter.read(1, &*out) {
                failed = true;
                break 'outer;
            }
            let s = &x.store.clauses[i as usize];
            if x.store.is_dead(i as usize) {
                continue;
            }
            for &l in x.store.maxima(i) {
                if !meter.read(1, &*out) {
                    failed = true;
                    break 'outer;
                }
                let lv = out.dl().lits.view(l, inv);
                let mut s_dom = None;
                let (ends, n) = from(lv, inv);
                for &(w, t, f) in &ends[..n] {
                    if w != u {
                        continue;
                    }
                    if matches!(f, RTerm::C(_) | RTerm::Fc(..)) && (gbody || s.gbody) && !prem_dom {
                        let dom = match s_dom {
                            Some(b) => b,
                            None => {
                                let Some(b) = super::dl_rules::has_dominated_local_head(
                                    &meter,
                                    &*out,
                                    ix,
                                    dx,
                                    &out.dl().lits,
                                    lv,
                                    s.c.head(),
                                    Some(l),
                                ) else {
                                    failed = true;
                                    break 'outer;
                                };
                                s_dom = Some(b);
                                b
                            }
                        };
                        if !dom {
                            continue;
                        }
                    }
                    if !for_each_all(ix, d, |a, b| {
                        if !meter.read(1, &*out) {
                            return false;
                        }
                        if dx.sub(ix, t, a) {
                            if matches!(f, RTerm::C(_)) && dx.is_top_pure_univ(b) {
                                return true;
                            }
                            let Some(made) = lit_admitted(ix, out, XLit::Atom(b, f)) else {
                                return false;
                            };
                            if let Made::Lit(m) = made
                                && !put_with_fact_parts_admitted(
                                    ix,
                                    st,
                                    out,
                                    found,
                                    true,
                                    s.fact,
                                    prem,
                                    s.c.body(),
                                    s.c.head(),
                                    Some(l),
                                    Some(m),
                                )
                            {
                                return false;
                            }
                        }
                        true
                    }) {
                        failed = true;
                        break 'outer;
                    }
                }
            }
        }
    }
    if failed {
        mark_interrupted(st);
        return false;
    }
    true
}

/// The role atom `v` read from each constant u at one of its ends: `(u, s, t)` for
/// `s(u, t)`, by the inverse role when u is its second term, on the stack without heap
/// allocation.
fn from(v: XLit, inv: impl Fn(Role) -> Option<Role>) -> ([(u32, Role, RTerm); 2], usize) {
    let mut out = [(0, 0, RTerm::X); 2];
    let mut n = 0;
    if let XLit::Role(s, a, b) = v {
        if let RTerm::C(u) = a {
            out[n] = (u, s, b);
            n += 1;
        }
        if let RTerm::C(u) = b
            && let Some(i) = inv(s)
        {
            out[n] = (u, i, a);
            n += 1;
        }
    }
    (out, n)
}

/// Hyper on a new premise `prem` of the role atom `s(u, f)`: the universals of the holders
/// of u, `owl:Thing` included, and the disjoint roles. The inference is ground when f is a
/// constant or a successor term of one, and the restriction then applies and no `gbody`-cut
/// premise takes part; otherwise it is local and every premise takes part.
#[allow(clippy::too_many_arguments)]
fn on_role<S: Sink>(
    ix: &Index,
    st: &State,
    out: &mut Guard<'_, S>,
    s: Role,
    u: u32,
    f: RTerm,
    prem: &Side,
    found: &mut Found,
    gbody: bool,
) -> bool {
    found.rule = "onrole";
    let dx = dix(ix);
    let inv = inv_of(ix, dx);
    let ground = matches!(f, RTerm::C(_) | RTerm::Fc(..));
    let meter = Meter::checks();
    let Some(prem_dom) = super::dl_rules::has_dominated_local_head(
        &meter,
        &*out,
        ix,
        dx,
        &out.dl().lits,
        XLit::Role(s, RTerm::C(u), f),
        &prem.1,
        None,
    ) else {
        return false;
    };
    let over = |b: Ex,
                pb: &[Lit],
                ph: &[Lit],
                without: Option<Lit>,
                fact: bool,
                found: &mut Found,
                out: &mut Guard<'_, S>|
     -> bool {
        for_each_all(ix, b, |t, c| {
            if !meter.read(1, &*out) {
                return false;
            }
            if dx.sub(ix, s, t) {
                if matches!(f, RTerm::C(_)) && dx.is_top_pure_univ(c) {
                    return true;
                }
                let Some(made) = lit_admitted(ix, out, XLit::Atom(c, f)) else {
                    return false;
                };
                if let Made::Lit(m) = made
                    && !put_with_fact_parts_admitted(
                        ix,
                        st,
                        out,
                        found,
                        ground,
                        fact,
                        prem,
                        pb,
                        ph,
                        without,
                        Some(m),
                    )
                {
                    return false;
                }
            }
            true
        })
    };
    if !(ground && gbody && !prem_dom) && !over(TOP, &[], &[], None, true, found, out) {
        return false;
    }
    if !(ground && gbody && !prem_dom) && !dx.top_alls.is_empty() {
        // `dx.top_alls` is sorted by `(role, filler)`, and `ix.roles.sup[s]` is the
        // transitively closed, deduplicated set of superroles of `s` (including `s` itself).
        // Visit only the matching role ranges instead of scanning unrelated roles.
        let supers: &[Role] = if s < dx.base {
            ix.roles
                .sup
                .get(s as usize)
                .filter(|v| !v.is_empty())
                .map_or(std::slice::from_ref(&s), |v| v.as_slice())
        } else {
            std::slice::from_ref(&s)
        };
        for &t in supers {
            if !meter.read(1, &*out) {
                return false;
            }
            let start = dx.top_alls.partition_point(|&(rt, _)| rt < t);
            for &(rt, c) in &dx.top_alls[start..] {
                if rt != t {
                    break;
                }
                if !meter.read(1, &*out) {
                    return false;
                }
                if matches!(f, RTerm::C(_)) && dx.is_top_pure_univ(c) {
                    continue;
                }
                let Some(made) = lit_admitted(ix, out, XLit::Atom(c, f)) else {
                    return false;
                };
                if let Made::Lit(m) = made
                    && !put_with_fact_parts_admitted(
                        ix,
                        st,
                        out,
                        found,
                        ground,
                        true,
                        prem,
                        &[],
                        &[],
                        None,
                        Some(m),
                    )
                {
                    return false;
                }
            }
        }
    }
    let Some(x) = dl(st) else { return true };
    if let Some(r) = x.root.as_deref() {
        for &(i, l) in r.by_const.get(&u).into_iter().flatten() {
            let c = &x.store.clauses[i as usize];
            if x.store.is_dead(i as usize) {
                continue;
            }
            let lv = out.dl().lits.view(l, inv);
            if let XLit::Atom(b, RTerm::C(w)) = lv
                && w == u
            {
                if ground && (gbody || c.gbody) && !prem_dom {
                    let Some(dom) = super::dl_rules::has_dominated_local_head(
                        &meter,
                        &*out,
                        ix,
                        dx,
                        &out.dl().lits,
                        lv,
                        c.c.head(),
                        Some(l),
                    ) else {
                        return false;
                    };
                    if !dom {
                        continue;
                    }
                }
                if c.gbody && c.c.head() == [l] {
                    match defer_ground_holder(ix, st, &*out, l, c.c.body()) {
                        Some(true) => continue,
                        Some(false) => {}
                        None => return false,
                    }
                }
                if !over(b, c.c.body(), c.c.head(), Some(l), c.fact, found, out) {
                    return false;
                }
            }
        }
        if !dx.rdis.is_empty() && dx.rdis.participates(s) {
            for &i in r.roles_of.get(&u).into_iter().flatten() {
                if !meter.read(1, &*out) {
                    return false;
                }
                let c = &x.store.clauses[i as usize];
                if x.store.is_dead(i as usize) {
                    continue;
                }
                for &l in x.store.maxima(i) {
                    if !meter.read(1, &*out) {
                        return false;
                    }
                    let lv = out.dl().lits.view(l, inv);
                    if ground && (gbody || c.gbody) && !prem_dom {
                        let Some(dom) = super::dl_rules::has_dominated_local_head(
                            &meter,
                            &*out,
                            ix,
                            dx,
                            &out.dl().lits,
                            lv,
                            c.c.head(),
                            Some(l),
                        ) else {
                            return false;
                        };
                        if !dom {
                            continue;
                        }
                    }
                    let (ends, n) = from(lv, inv);
                    for &(w, t, g) in &ends[..n] {
                        if w == u && g == f {
                            let Some(is_clash) = dx
                                .rdis
                                .clashes_polled(s, t, |units| meter.read(units, &*out))
                            else {
                                return false;
                            };
                            if is_clash
                                && !put_with_fact_parts_admitted(
                                    ix,
                                    st,
                                    out,
                                    found,
                                    ground,
                                    c.fact,
                                    prem,
                                    c.c.body(),
                                    c.c.head(),
                                    Some(l),
                                    None,
                                )
                            {
                                return false;
                            }
                        }
                    }
                }
            }
        }
    }
    true
}

/// Adds a clause the root's rules derived: the empty clause makes the root unsatisfiable,
/// and any other clause goes to the store unless it is redundant. The root has no units
/// over x, so even a unit is stored.
pub(super) fn derive<S: Sink>(ix: &Index, st: &mut State, side: Side, out: &mut S) {
    let _ = derive_covered(ix, st, side, 0, out);
}

/// [`derive`], carrying `covered_payload` bytes of an active [`Sink::admit_dl`] reservation
/// for the source literal buffer into the store. Returns `true` when `covered_payload` was
/// settled by `commit_dl`.
fn derive_covered<S: Sink>(
    ix: &Index,
    st: &mut State,
    (mut body, mut head): Side,
    covered_payload: usize,
    out: &mut S,
) -> bool {
    // the empty clause the root derived waits on its list and makes it unsatisfiable, so
    // that nothing the root derives after it matters (item 1260)
    if st.bottom
        || out
            .dl()
            .root_empty
            .load(std::sync::atomic::Ordering::Relaxed)
    {
        return false;
    }
    out.dl().count_root(1);
    out.worked(1);
    if !super::dl_rules::simplify_irreflexive(ix, st, &body, &mut head, out) {
        return false;
    }
    let inv = inv_of(ix, dix(ix));
    let lits = &out.dl().lits;
    body.retain(|&l| !matches!(lits.view(l, inv), XLit::Atom(TOP, _)));
    if !super::dl_rules::simplify_rooted_head(ix, st, &mut head, true, out) {
        return false;
    }
    let lits = &out.dl().lits;
    body.sort_unstable();
    body.dedup();
    head.sort_unstable();
    head.dedup();
    // Γ ∧ A → Δ ∨ A and Γ → Δ ∨ s ≈ t ∨ s ≉ t
    if head.iter().any(|l| body.binary_search(l).is_ok()) || lits.complementary(&head, inv) {
        return false;
    }
    if body.is_empty() && head.is_empty() {
        out.dl()
            .root_empty
            .store(true, std::sync::atomic::Ordering::Relaxed);
        out.me(Concl::Sub(BOTTOM));
        return false;
    }
    if let Some(x) = ds_admit(st, out) {
        x.store
            .add_sorted_parts_admitted(body, head, covered_payload, (false, false, None), out)
            .1
    } else {
        false
    }
}

/// Whether a clause is a marker `A → A`.
pub(super) fn is_marker(c: &Clause) -> bool {
    c.body().len() == 1 && c.body() == c.head()
}

/// Join on a new premise `prem` of the clause `c`, whose maximal literal is `l`: when l is a
/// ground atom or an equality of constants, the processed clauses with l in the body. A
/// marker is no premise on either side, since its conclusion would be the other premise,
/// and a selected clause is no premise on the side of the head, as ordered resolution
/// with selection has it. A Join of two clauses that hold neither x nor y is a ground
/// inference, and its conclusion then holds neither, so the restriction applies to the
/// conclusion as [`super::dl_rules::join_exempt`] says.
#[allow(clippy::too_many_arguments)]
pub(super) fn join_head<S: Sink>(
    ix: &Index,
    st: &State,
    c: &Clause,
    l: Lit,
    prem: &Side,
    found: &mut Found,
    out: &mut Guard<'_, S>,
    gbody: bool,
) -> bool {
    let inv = inv_of(ix, dix(ix));
    if super::dl_rules::select_ground()
        && let Some(step) = body_eq::Descent::new(l, out.dl().lits.view(l, inv))
        && !step.on_equality(
            ix,
            st,
            c.body().is_empty() && c.head().len() == 1,
            found,
            out,
        )
    {
        return false;
    }
    found.rule = "joinh";
    if is_marker(c) || gbody {
        return true;
    }
    let Some(x) = dl(st) else { return true };
    for &i in x.store.by_ground.get(&l).into_iter().flatten() {
        let s = &x.store.clauses[i as usize];
        if x.store.is_dead(i as usize) || is_marker(&s.c) {
            continue;
        }
        if super::dl_rules::join_restricted_parts(
            &out.dl().lits,
            inv,
            &prem.0,
            &prem.0,
            s.c.body(),
            Some(l),
            &prem.1,
            None,
            s.c.head(),
        ) {
            continue;
        }
        let extra_b = s.c.body().iter().filter(|&&m| m != l).count();
        let Some(bytes) = side_exact_bytes(prem.0.len() + extra_b, prem.1.len() + s.c.head().len())
        else {
            out.speculative_overflow();
            return false;
        };
        if !found.push_admitted(
            bytes,
            || {
                let mut b = Vec::with_capacity(prem.0.len() + extra_b);
                b.extend_from_slice(&prem.0);
                b.extend(s.c.body().iter().copied().filter(|&m| m != l));
                let mut h = Vec::with_capacity(prem.1.len() + s.c.head().len());
                h.extend_from_slice(&prem.1);
                h.extend_from_slice(s.c.head());
                (b, h)
            },
            out,
        ) {
            return false;
        }
    }
    true
}

/// Join on a new clause `c` with ground literals in its body: for each, the processed
/// clauses where it is maximal. The restriction on ground inferences applies to its
/// conclusions as [`super::dl_rules::join_exempt`] says.
pub(super) fn join_body<S: Sink>(
    ix: &Index,
    st: &State,
    c: &Clause,
    found: &mut Found,
    out: &mut Guard<'_, S>,
) -> bool {
    if is_marker(c) {
        return true;
    }
    let inv = inv_of(ix, dix(ix));
    // each body literal tested, each index entry read and each literal that the restriction,
    // the size of the head and the copy read is a read of the meter (item 1280), in spans
    // that meet its checks as they go, and a stop is false
    let meter = Meter::checks();
    // a body has no repeats, so the residual body of each of its literals is one shorter
    let rest_b_len = c.body().len().saturating_sub(1);
    let rest_h_len = c.head().len();
    for &l in c.body() {
        if !meter.read(1, &*out) {
            return false;
        }
        if l.kind() != XL || !out.dl().lits.view(l, inv).is_ground() {
            continue;
        }
        if super::dl_rules::select_ground() && !body_eq::on_guard(ix, st, c, l, &meter, found, out)
        {
            return false;
        }
        found.rule = "joinb";
        let Some(x) = dl(st) else { return true };
        for &i in x.store.by_xl.get(&l).into_iter().flatten() {
            if !meter.read(1, &*out) {
                return false;
            }
            let s = &x.store.clauses[i as usize];
            if !x.store.is_dead(i as usize) && !s.gbody && !is_marker(&s.c) {
                let o: &Guard<'_, S> = out;
                match join_restricted_parts_read(
                    &meter,
                    o,
                    &o.dl().lits,
                    inv,
                    s.c.body(),
                    s.c.body(),
                    c.body(),
                    Some(l),
                    s.c.head(),
                    Some(l),
                    c.head(),
                ) {
                    None => return false,
                    Some(true) => continue,
                    Some(false) => {}
                }
                let Some(s_h_len) = head_extra_read(&meter, o, s.c.head(), Some(l)) else {
                    return false;
                };
                let Some(bytes) =
                    side_exact_bytes(s.c.body().len() + rest_b_len, s_h_len + rest_h_len)
                else {
                    out.speculative_overflow();
                    return false;
                };
                let skip = |v: &mut Vec<Lit>, src: &[Lit], o: &Guard<'_, S>| {
                    meter.scan(src, o, |&m| {
                        if m != l {
                            v.push(m);
                        }
                        true
                    })
                };
                if !found.try_push_admitted(
                    bytes,
                    |o| {
                        let mut b = Vec::with_capacity(s.c.body().len() + rest_b_len);
                        if !meter.extend(&mut b, s.c.body(), o) {
                            return None;
                        }
                        skip(&mut b, c.body(), o)?;
                        let mut h = Vec::with_capacity(s_h_len + rest_h_len);
                        skip(&mut h, s.c.head(), o)?;
                        meter.extend(&mut h, c.head(), o).then_some((b, h))
                    },
                    out,
                ) {
                    return false;
                }
            }
        }
    }
    true
}

/// [`super::dl_rules::join_restricted_parts`], reading each literal it tests through
/// `meter` in spans, `None` once a check of the bounds stopped the meter.
#[allow(clippy::too_many_arguments)]
fn join_restricted_parts_read<S: Sink + ?Sized>(
    meter: &Meter,
    out: &S,
    lits: &super::dl_clause::Lits,
    inv: impl Fn(Role) -> Option<Role> + Copy,
    hb: &[Lit],
    b1: &[Lit],
    b2: &[Lit],
    without_b2: Option<Lit>,
    h1: &[Lit],
    without_h1: Option<Lit>,
    h2: &[Lit],
) -> Option<bool> {
    let g = |l: Lit| l.kind() == XL && no_xy(lits.view(l, inv));
    match super::dl_rules::join_exempt() {
        1 => return Some(false),
        // whether `hb` holds a ground literal, which a scan ends at
        2 if meter.scan(hb, out, |&l| !g(l))? => return Some(false),
        _ => {}
    }
    let has_body = !b1.is_empty() || !meter.scan(b2, out, |&l| Some(l) == without_b2)?;
    if !has_body {
        return Some(false);
    }
    Some(
        meter.scan(b1, out, |&l| g(l))?
            && meter.scan(b2, out, |&l| Some(l) == without_b2 || g(l))?
            && meter.scan(h1, out, |&l| Some(l) == without_h1 || g(l))?
            && meter.scan(h2, out, |&l| g(l))?,
    )
}

/// The constants of a literal, inside `f_e(u)` included.
fn consts(v: XLit, out: &mut Vec<u32>) {
    let (ts, n) = terms_of(v);
    for t in &ts[..n] {
        if let RTerm::C(u) | RTerm::Fc(_, u) = t {
            out.push(*u);
        }
    }
}

/// The rules of a context other than the root on a new premise `prem` of the clause `c`,
/// whose maximal literal is the interned literal `l`: the context registers with the root
/// for the constants of l, sends its successors the marker of a ground l, resolves a ground
/// l with the clauses that have it in the body (Join), and runs the rules at the constants
/// of l, Hyper with x bound to a constant and Succ over `f_e(u)`, with its own clauses.
#[allow(clippy::too_many_arguments)]
pub(super) fn on_max<S: Sink>(
    ix: &Index,
    me: Ex,
    st: &mut State,
    c: &Clause,
    l: Lit,
    prem: &Side,
    found: &mut Found,
    out: &mut Guard<'_, S>,
    gbody: bool,
) -> bool {
    let dx = dix(ix);
    let v = out.dl().lits.view(l, inv_of(ix, dx));
    if let Some(root) = dx.root {
        let mut us = Vec::new();
        consts(v, &mut us);
        edge_to(root, me, st, us, out);
    }
    if ground_trigger(v) {
        ground_out(ix, st, l, out);
        if out.dl().mrepair & MREPAIR_ON != 0
            && !is_marker(c)
            && let Some(root) = dx.root
            && !m_note(ix, root, me, st, l, prem, out)
        {
            return true;
        }
    }
    if !join_head(ix, st, c, l, prem, found, out, gbody) {
        return false;
    }
    at_consts(ix, me, st, l, v, prem, found, out, gbody)
}

/// A context other than the root takes a clause the root sent, a processed root clause with
/// an empty body over one of the constants the context registered for, once.
pub fn rpred_c<S: Sink>(ix: &Index, st: &mut State, cid: u32, out: &mut S) -> bool {
    if st.bottom {
        return false;
    }
    let Some(x) = ds_admit(st, out) else {
        return false;
    };
    let Some(r) = root_admit(x, out) else {
        x.store.interrupted = true;
        return false;
    };
    match RootSt::ins_admit(&mut r.seen, cid, out) {
        Some(true) => {}
        Some(false) => return false,
        None => {
            x.store.interrupted = true;
            return false;
        }
    }
    let c = out.dl().table.get(cid);
    debug_assert!(c.body().is_empty(), "the root sends its facts");
    let mut found = Found::default();
    found.rule = "rpred";
    found.push((Vec::new(), c.head().to_vec()));
    // Keep the root's table id while draining only when forwarding units (item 1061) or
    // tracking `Stored::from_root` provenance in promoting contexts (item 1435).
    let track_from_root =
        out.dl().rooted_subsumed && !dix(ix).counting && super::dl_rules::can_promote(dix(ix), st);
    let root_id = (out.dl().forwards_facts() || track_from_root).then_some(cid);
    let x = ds(st);
    x.taking_fact = true;
    x.taking_root_id = root_id;
    drain(ix, st, found, out);
    let x = ds(st);
    x.taking_fact = false;
    x.taking_root_id = None;
    true
}

/// The root takes a fact that a hypothetical successor derived, a clause with an empty
/// body whose literals hold neither `x` nor `y`: the successor has the empty core and no
/// assumption, so its clauses hold of every element, and this one holds in every model of
/// the ontology. The root derives it as its own, and the redundancy of its store leaves out
/// one that it holds already.
pub fn rfact<S: Sink>(ix: &Index, st: &mut State, cid: u32, out: &mut S) -> bool {
    if st.bottom {
        return false;
    }
    if out.stopped() {
        mark_interrupted(st);
        return true;
    }
    let c = out.dl().table.get(cid);
    debug_assert!(c.body().is_empty(), "a promoted fact has no body");
    // The sender normalized the clause before promotion. Seed `owl:Thing` consequences
    // for any new auxiliary constants of the Nom rule before checking subsumption.
    let meter = Meter::checks();
    if let Some(nom) = dix(ix).nom.as_deref() {
        let aux = nom.first();
        let inv = inv_of(ix, dix(ix));
        let len = out.dl().table.get(cid).head().len();
        for k in 0..len {
            if !meter.read(1, &*out) {
                mark_interrupted(st);
                return true;
            }
            let l = out.dl().table.get(cid).head()[k];
            let (ts, n) = terms_of(out.dl().lits.view(l, inv));
            for &t in &ts[..n] {
                if let RTerm::C(u) | RTerm::Fc(_, u) = t
                    && u >= aux
                    && !seed_aux(ix, st, u, out)
                {
                    return true;
                }
            }
        }
    }
    let c = out.dl().table.get(cid);
    if let Some(x) = dl(st) {
        let mut sig = 0;
        let scanned = meter.scan(c.head(), out, |l| {
            sig |= l.sig_bit();
            true
        });
        let redundant = scanned.and_then(|_| {
            x.store
                .subsumed_with(c.body(), c.head(), sig, &mut |n| meter.read(n, out))
        });
        match redundant {
            Some(true) => return true,
            Some(false) => {}
            None => {
                mark_interrupted(st);
                return true;
            }
        }
    }

    let Some(bytes) = side_exact_bytes(0, c.head().len()) else {
        out.speculative_overflow();
        mark_interrupted(st);
        return true;
    };
    let mut guard = Guard::new(out);
    let mut found = Found::default();
    found.root = true;
    found.rule = "rfact";
    if !found.try_push_admitted(
        bytes,
        |guard| {
            let src = guard.dl().table.get(cid).head();
            let mut head = Vec::with_capacity(src.len());
            meter
                .extend(&mut head, src, guard)
                .then_some((Vec::new(), head))
        },
        &mut guard,
    ) {
        mark_interrupted(st);
        return true;
    }
    drain_with_admitted(ix, st, found, &mut guard, &RootDerive);
    true
}

/// The context v registers with the root for the constant u, which a maximal literal of
/// one of its clauses or a ground literal in one of its bodies mentions.
#[cfg(test)]
pub fn redge<S: Sink>(st: &mut State, v: Ex, u: u32, out: &mut S) -> bool {
    register(st, v, vec![u], out)
}

/// [`redge`], seeding `owl:Thing` consequences at a new auxiliary constant of the Nom rule.
pub fn redge_at<S: Sink>(ix: &Index, st: &mut State, v: Ex, u: u32, out: &mut S) -> bool {
    if !register(st, v, vec![u], out) {
        return false;
    }
    seed_aux(ix, st, u, out);
    true
}

/// The root registers v for the constants `us`, and v gets the root's facts over the new
/// ones.
fn register<S: Sink>(st: &mut State, v: Ex, mut us: Vec<u32>, out: &mut S) -> bool {
    us.sort_unstable();
    us.dedup();
    let bottom = st.bottom;
    let Some(x) = ds_admit(st, out) else {
        return false;
    };
    if root_admit(x, out).is_none() {
        x.store.interrupted = true;
        return false;
    }
    let mut new = Vec::new();
    let pairs = out.dl().mrepair & (MREPAIR_ON | MREPAIR_WIDE) == MREPAIR_ON;
    let mut held: Option<MHeld> = None;
    for &u in &us {
        if x.root
            .as_deref()
            .is_some_and(|r| r.edge_set.contains(&(v, u)))
        {
            continue;
        }
        if pairs && held.is_none() {
            let Some(m) = mrep_admit(x, out) else {
                x.store.interrupted = true;
                return false;
            };
            held = Some(m);
        }
        let r = x.root.as_deref_mut().expect("made above");
        let need_reg = held.as_ref().is_some_and(|m| !m.reach_set.contains(&v));
        let Some(bound) = (|| {
            let mut b = set_insert_bound(&r.edge_set, &(v, u))?;
            b = b.checked_add(map_vec_push_bound(&r.edges, &u)?)?;
            if need_reg {
                b = b.checked_add(map_vec_push_bound(&held.as_ref()?.regs, &v)?)?;
            }
            Some(b)
        })() else {
            out.speculative_overflow();
            x.store.interrupted = true;
            return false;
        };
        if bound > 0 && !out.admit_dl(bound) {
            x.store.interrupted = true;
            return false;
        }
        let mut delta = set_insert_delta(&mut r.edge_set, (v, u)).unwrap_or(0)
            + map_vec_push_dedup(&mut r.edges, u, v);
        if need_reg && let Some(m) = held.as_mut() {
            delta += map_vec_push_dedup(&mut m.regs, v, u);
        }
        if bound > 0 {
            out.commit_dl(bound, delta);
        }
        new.push(u);
    }
    if new.is_empty() {
        return false;
    }
    // an unsatisfiable root sends the empty clause to every context registered with it
    if bottom {
        let Some(id) = super::dl_rules::DlRun::empty_admitted(out) else {
            x.store.interrupted = true;
            return false;
        };
        out.send(v, Concl::RPred(id));
        return true;
    }
    let mut ids: Vec<u32> = Vec::new();
    {
        let r = x.root.as_deref().expect("made above");
        for &u in &new {
            for &i in r.ready.get(&u).into_iter().flatten() {
                if !x.store.is_dead(i as usize) {
                    ids.push(i);
                }
            }
        }
    }
    ids.sort_unstable();
    ids.dedup();
    for i in ids {
        if let Some(msg) = registered_message(x, i, out) {
            out.send(v, msg);
        }
    }
    if out.dl().mrepair & MREPAIR_ON != 0 {
        let m = held.or_else(|| mrep_get(x, out));
        if !pairs || m.as_ref().is_some_and(|m| m.reach_set.contains(&v)) {
            m_registered(x, m.as_deref(), v, &new, out);
        }
    }
    true
}

/// The ready index holds root facts and conditional equality markers. A marker
/// carries its own assumption to the registrant, even across unrelated holders.
fn registered_message<S: Sink>(x: &mut DlSt, id: u32, out: &mut S) -> Option<Concl> {
    let c = &x.store.clauses[id as usize].c;
    if is_marker(c) {
        Some(Concl::HypL(c.head()[0].xid()))
    } else {
        pred_id(x, id, out).map(Concl::RPred)
    }
}

/// Offer a root fact or the spelling of a constant equality to contexts
/// registered for its constants, and record it for later registrations.
fn offer<S: Sink>(ix: &Index, st: &mut State, id: u32, c: &Clause, out: &mut S) {
    let inv = inv_of(ix, dix(ix));
    if st.bottom
        || !(c.body().is_empty()
            || super::dl_rules::select_ground()
                && is_marker(c)
                && body_eq::Descent::new(c.head()[0], out.dl().lits.view(c.head()[0], inv))
                    .is_some())
    {
        return;
    }
    // the head's literals, the constants' lookups and their registrations are each a read
    // of the meter (item 1280), and the destinations are admitted before they are listed
    let meter = Meter::checks();
    let lits = &out.dl().lits;
    let mut keys = Vec::new();
    for &l in c.head() {
        if !meter.read(1, &*out) {
            mark_interrupted(st);
            return;
        }
        consts(lits.view(l, inv), &mut keys);
    }
    keys.sort_unstable();
    keys.dedup();
    let Some(x) = ds_admit(st, out) else { return };
    let Some(r) = root_admit(x, out) else {
        x.store.interrupted = true;
        return;
    };
    for &u in &keys {
        if !RootSt::push_admit(&mut r.ready, u, id, out) {
            x.store.interrupted = true;
            return;
        }
    }
    let mut n = Some(0usize);
    for u in &keys {
        if !meter.read(1, &*out) {
            x.store.interrupted = true;
            return;
        }
        n = n.and_then(|n| n.checked_add(r.edges.get(u).map_or(0, Vec::len)));
    }
    let Some(bytes) = n.and_then(|n| n.checked_mul(std::mem::size_of::<Ex>())) else {
        out.speculative_overflow();
        x.store.interrupted = true;
        return;
    };
    let mut guard = Guard::new(out);
    if !guard.admit_add(bytes) {
        x.store.interrupted = true;
        return;
    }
    let mut to: Vec<Ex> = Vec::with_capacity(n.unwrap_or(0));
    for u in &keys {
        for &v in r.edges.get(u).into_iter().flatten() {
            if !meter.read(1, &guard) {
                x.store.interrupted = true;
                return;
            }
            to.push(v);
        }
    }
    to.sort_unstable();
    to.dedup();
    if to.is_empty() {
        return;
    }
    let Some(msg) = registered_message(x, id, &mut guard) else {
        return;
    };
    for v in to {
        guard.send(v, msg);
    }
}

/// The root became unsatisfiable: every context registered with it takes the empty clause.
pub(super) fn bottom<S: Sink>(st: &State, out: &mut S) {
    let Some(r) = dl(st).and_then(|x| x.root.as_deref()) else {
        return;
    };
    if r.edges.is_empty() {
        return;
    }
    let mut to: Vec<Ex> = r.edge_set.iter().map(|&(v, _)| v).collect();
    to.sort_unstable();
    to.dedup();
    let Some(id) = super::dl_rules::DlRun::empty_admitted(out) else {
        return;
    };
    for v in to {
        out.send(v, Concl::RPred(id));
    }
}

/// Whether a literal is a successor trigger of Definition 4 that is ground: an atom or a
/// role atom over constants, or an equality of constants. Every predicate is taken as one
/// that a body of the ontology mentions.
fn ground_trigger(v: XLit) -> bool {
    use RTerm::C;
    matches!(
        v,
        XLit::Atom(_, C(_)) | XLit::Role(_, C(_), C(_)) | XLit::Eq(C(_), C(_))
    )
}

/// The context's state for the rules that involve the root, made with its first use and
/// counted then.
#[cfg(test)]
fn rst<'a, S: Sink>(st: &'a mut State, out: &S) -> &'a mut RootSt {
    root_of(ds(st), out)
}

/// [`rst`] for a context's state for Tier D.
#[cfg(test)]
fn root_of<'a, S: Sink>(x: &'a mut super::dl_rules::DlSt, out: &S) -> &'a mut RootSt {
    if x.root.is_none() {
        out.dl().grow(std::mem::size_of::<RootSt>());
    }
    x.root.get_or_insert_with(Box::default)
}

/// Pre-admits and ensures `x.root` is allocated.
pub(super) fn root_admit<'a, S: Sink>(
    x: &'a mut super::dl_rules::DlSt,
    out: &mut S,
) -> Option<&'a mut RootSt> {
    if x.root.is_some() {
        return x.root.as_deref_mut();
    }
    let need = std::mem::size_of::<RootSt>();
    if !out.admit_dl(need) {
        return None;
    }
    let r = x.root.get_or_insert_with(Box::default);
    out.commit_dl(need, need);
    Some(r)
}

/// The successors of a context: those it registered with over `f_e(x)` and over `f_e(u)`,
/// and the EL successors of its unit existential restrictions, other than those into a
/// singleton, which name their constant in place of a successor (item 822).
fn successors(ix: &Index, st: &State) -> Vec<Ex> {
    let mut v: Vec<Ex> = Vec::new();
    if let Some(x) = dl(st) {
        v.extend(x.edges().iter().map(|&(_, w)| w));
        if let Some(r) = x.root.as_deref() {
            v.extend(r.by_succ.keys().copied());
        }
    }
    for &d in &st.subs {
        let h = ix.head(d);
        if let Node::Exist(..) = h.node
            && super::dl_rules::into_nominal(ix, d).is_none()
        {
            v.push(h.succ);
        }
    }
    v.sort_unstable();
    v.dedup();
    v
}

/// [`successors`], for the copy of the marker pass, reading each edge, successor of the
/// root's and subsumer it scans through `rd` and charging the sort of what it found before
/// the sort, `None` once a check of the bounds stopped the copy (roadmap item 1260). The
/// sort is one library call, which no check splits.
fn successors_read(ix: &Index, st: &State, rd: &mut Reads) -> Option<Vec<Ex>> {
    let mut v: Vec<Ex> = Vec::new();
    if let Some(x) = dl(st) {
        for &(_, w) in x.edges() {
            if !rd.read(1) {
                return None;
            }
            #[cfg(test)]
            super::dl_rules::meter_probe::visit(1);
            v.push(w);
        }
        if let Some(r) = x.root.as_deref() {
            for &w in r.by_succ.keys() {
                if !rd.read(1) {
                    return None;
                }
                #[cfg(test)]
                super::dl_rules::meter_probe::visit(1);
                v.push(w);
            }
        }
    }
    for &d in &st.subs {
        if !rd.read(1) {
            return None;
        }
        #[cfg(test)]
        super::dl_rules::meter_probe::visit(1);
        let h = ix.head(d);
        if let Node::Exist(..) = h.node
            && super::dl_rules::into_nominal(ix, d).is_none()
        {
            v.push(h.succ);
        }
    }
    if !rd.read(v.len()) {
        return None;
    }
    v.sort_unstable();
    // the repeats removed one successor at a time
    let mut w = 0;
    for i in 0..v.len() {
        if !rd.read(1) {
            return None;
        }
        #[cfg(test)]
        super::dl_rules::meter_probe::visit(1);
        if w == 0 || v[w - 1] != v[i] {
            v[w] = v[i];
            w += 1;
        }
    }
    v.truncate(w);
    Some(v)
}

/// Succ's ground triggers: a new maximal ground atom or equality of constants of the
/// context goes to each of its successors as a marker.
fn ground_out<S: Sink>(ix: &Index, st: &mut State, l: Lit, out: &mut S) {
    let Some(x) = ds_admit(st, out) else { return };
    let Some(r) = root_admit(x, out) else {
        x.store.interrupted = true;
        return;
    };
    let xid = l.xid();
    if r.ground_positions.contains_key(&xid) {
        return;
    }
    let positions = &mut r.ground_positions;
    let before = positions.capacity();
    let entry = std::mem::size_of::<(u32, u32)>();
    let Some((position, bound)) = (|| {
        let position = u32::try_from(r.ground.len()).ok()?;
        let map = hash_table_grow_bound(positions.len(), before, 1, entry)?;
        Some((position, map.checked_add(vec_grow_bound(&r.ground)?)?))
    })() else {
        out.speculative_overflow();
        x.store.interrupted = true;
        return;
    };
    if bound > 0 && !out.admit_dl(bound) {
        x.store.interrupted = true;
        return;
    }
    positions.insert(xid, position);
    let delta = hash_table_bytes(positions.capacity(), entry) - hash_table_bytes(before, entry)
        + vec_push_delta(&mut r.ground, xid);
    if bound > 0 {
        out.commit_dl(bound, delta);
    }
    let to = successors(ix, st);
    let x = ds(st);
    let r = x.root.as_deref_mut().expect("root initialized above");
    for w in to {
        match r.record_ground_send(w, xid, Some(position), out) {
            Some(true) => out.send(w, Concl::HypL(xid)),
            Some(false) => {}
            None => {
                x.store.interrupted = true;
                return;
            }
        }
    }
}

/// A new successor w of the context takes the markers of the context's maximal ground
/// literals.
pub(super) fn new_succ<S: Sink>(st: &mut State, w: Ex, out: &mut S) {
    if out.dl().mrepair & (MREPAIR_ON | MREPAIR_WIDE) == MREPAIR_ON
        && dl(st)
            .and_then(|x| mrep_peek(x, out, |m| m.reached))
            .unwrap_or(false)
    {
        m_tell(st, w, out);
    }
    let Some(x) = st.extra.as_mut().and_then(|x| x.dl.as_deref_mut()) else {
        return;
    };
    let Some(r) = x.root.as_deref_mut() else {
        return;
    };
    for position in r.next_ground_send(w)..r.ground.len() {
        let xid = r.ground[position];
        match r.record_ground_send(w, xid, Some(position as u32), out) {
            Some(true) => out.send(w, Concl::HypL(xid)),
            Some(false) => {}
            None => {
                x.store.interrupted = true;
                return;
            }
        }
    }
}

/// The marker `l → l` of a ground literal that a predecessor holds as a maximal literal.
pub fn hyp_l<S: Sink>(st: &mut State, xid: u32, out: &mut S) -> bool {
    if st.bottom {
        return false;
    }
    let l = Lit::xl(xid);
    let Some(x) = ds_admit(st, out) else {
        return false;
    };
    let Some(r) = root_admit(x, out) else {
        x.store.interrupted = true;
        return false;
    };
    match RootSt::ins_admit(&mut r.gmarks, xid, out) {
        Some(true) => {}
        Some(false) => return false,
        None => {
            x.store.interrupted = true;
            return false;
        }
    }
    let _ = x.store.add_admitted(Clause::new(vec![l], vec![l]), out);
    true
}

/// A context other than the root registers with the root for the constants of the ground
/// literals in the body of its new clause c.
pub(super) fn register_body<S: Sink>(ix: &Index, me: Ex, st: &mut State, c: &Clause, out: &mut S) {
    let dx = dix(ix);
    let Some(root) = dx.root else { return };
    let inv = inv_of(ix, dx);
    let mut us = Vec::new();
    for &l in c.body() {
        if l.kind() == XL {
            let v = out.dl().lits.view(l, inv);
            if v.is_ground() {
                consts(v, &mut us);
            }
        }
    }
    edge_to(root, me, st, us, out);
}

/// Registers `me` (other than the root) with the root for every constant appearing in
/// `max` (inside `f_e(u)` included), without scratch allocation, so `r.edged` holds them
/// before `Eqs::on_max` and `dl_root::on_max` check [`shared`].
pub(super) fn register_max<S: Sink>(ix: &Index, me: Ex, st: &mut State, max: &[Lit], out: &mut S) {
    let dx = dix(ix);
    let Some(root) = dx.root else { return };
    let inv = inv_of(ix, dx);
    for &l in max {
        if l.kind() != XL {
            continue;
        }
        let (ts, n) = terms_of(out.dl().lits.view(l, inv));
        for &t in &ts[..n] {
            if let RTerm::C(u) | RTerm::Fc(_, u) = t {
                let Some(x) = ds_admit(st, out) else { return };
                let Some(r) = root_admit(x, out) else {
                    x.store.interrupted = true;
                    return;
                };
                match RootSt::ins_admit(&mut r.edged, u, out) {
                    Some(true) => out.send(root, Concl::REdge(me, u)),
                    Some(false) => {}
                    None => {
                        x.store.interrupted = true;
                        return;
                    }
                }
            }
        }
    }
}

/// The context `me`, other than the root, registers with the root for the constants
/// `us`, once each.
fn edge_to<S: Sink>(root: Ex, me: Ex, st: &mut State, us: Vec<u32>, out: &mut S) {
    if us.is_empty() {
        return;
    }
    let Some(x) = ds_admit(st, out) else { return };
    let Some(r) = root_admit(x, out) else {
        x.store.interrupted = true;
        return;
    };
    for u in us {
        match RootSt::ins_admit(&mut r.edged, u, out) {
            Some(true) => out.send(root, Concl::REdge(me, u)),
            Some(false) => {}
            None => {
                x.store.interrupted = true;
                return;
            }
        }
    }
}

/// Succ in the context `me` for the successor term `f_e(u)`: the successor is e's
/// hypothetical successor, which has the empty core. A new edge registers the context with
/// it, sends it the markers of the context's ground literals when it is a new successor,
/// and replays the clauses it already sent for the new constant.
fn succ_at<S: Sink>(
    ix: &Index,
    me: Ex,
    st: &mut State,
    e: Ex,
    u: u32,
    found: &mut Found,
    out: &mut Guard<'_, S>,
) -> Ex {
    found.rule = "succ";
    let dx = dix(ix);
    let w = dx.hyp.get(&e).copied().unwrap_or(TOP);
    let Some(x) = ds_admit(st, out) else {
        return w;
    };
    let Some(r) = root_admit(x, out) else {
        x.store.interrupted = true;
        return w;
    };
    if r.succ_set.contains(&(e, u)) {
        return w;
    }
    let Some(bound) = set_insert_bound(&r.succ_set, &(e, u))
        .and_then(|a| map_vec_push_bound(&r.by_succ, &w).and_then(|b| a.checked_add(b)))
    else {
        out.speculative_overflow();
        x.store.interrupted = true;
        return w;
    };
    if bound > 0 && !out.admit_dl(bound) {
        x.store.interrupted = true;
        return w;
    }
    let fresh = !r.by_succ.contains_key(&w);
    let delta = set_insert_delta(&mut r.succ_set, (e, u)).unwrap_or(0)
        + map_vec_push_dedup(&mut r.by_succ, w, (e, u));
    if bound > 0 {
        out.commit_dl(bound, delta);
    }
    out.send(w, Concl::DEdge(me, e));
    if fresh {
        new_succ(st, w, out);
    }
    let share = out.dl().shared_facts;
    if share {
        let mut failed = false;
        if let Some(pend) = st
            .extra
            .as_mut()
            .and_then(|x| x.dl.as_deref_mut())
            .and_then(|x| x.root.as_deref_mut())
            .and_then(|r| r.pred_pending.get_mut(&w))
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
            return w;
        }
    }
    if let Some(cids) = dl(st).and_then(|x| x.pred_in.get(&w)) {
        for &cid in cids {
            if share
                && super::dl_rules::constants_only(ix, dx, &out.dl().lits, out.dl().table.get(cid))
            {
                continue;
            }
            if !root_pred(ix, st, e, u, cid, None, found, out) {
                mark_interrupted(st);
                return w;
            }
        }
    }
    w
}

#[derive(Clone, Copy)]
enum PredClause<'a> {
    ById(u32),
    #[allow(dead_code)]
    Ref(&'a Clause),
}

fn resolve_pred_clause<'a, S: Sink>(
    g: &'a Option<&mut Guard<'_, S>>,
    fb: Option<&'a super::dl_clause::Lits>,
    clause: PredClause<'a>,
) -> (&'a super::dl_clause::Lits, &'a Clause) {
    let lits = match (g, fb) {
        (Some(g), _) => &g.dl().lits,
        (None, Some(l)) => l,
        (None, None) => unreachable!(),
    };
    let c = match clause {
        PredClause::ById(cid) => g.as_ref().expect("guard for cid").dl().table.get(cid),
        PredClause::Ref(c) => c,
    };
    (lits, c)
}

/// Pred along the edge over `f_e(u)` with the clause `cid` of its successor, in any context:
/// y is read as u and x as `f_e(u)`. Each body atom `B(x)` takes a premise whose maximal
/// literal is `B(f_e(u))`, each role atom `s(y, x)` one whose maximal literal is a role
/// atom below s from u to `f_e(u)`, and the ground body literals stay. `fixed` is the
/// premise that a new clause gives for one of these literals. The successor's core is
/// empty, so no core atom is resolved.
#[allow(clippy::too_many_arguments)]
pub(super) fn root_pred<S: Sink>(
    ix: &Index,
    st: &State,
    e: Ex,
    u: u32,
    cid: u32,
    fixed: Option<(Lit, &Side)>,
    found: &mut Found,
    guard: &mut Guard<'_, S>,
) -> bool {
    root_pred_of_admitted(
        ix,
        st,
        e,
        u,
        PredClause::ById(cid),
        fixed,
        found,
        Some(guard),
        None,
        super::dl_rules::sel_partners_x(),
    )
}

/// [`root_pred`], whose premises over `f_e(u)` include the fully selected clauses (`s.sel`)
/// when `include_selected` is set, as Hyper over x has them under
/// [`super::dl_rules::sel_partners_x`].
#[cfg(test)]
#[allow(clippy::too_many_arguments)]
fn root_pred_of(
    ix: &Index,
    st: &State,
    e: Ex,
    u: u32,
    c: &Clause,
    fixed: Option<(Lit, &Side)>,
    found: &mut Found,
    lits: &super::dl_clause::Lits,
    include_selected: bool,
) {
    struct NoSink;
    impl Sink for NoSink {
        fn send(&mut self, _: Ex, _: Concl) {}
        fn me(&mut self, _: Concl) {}
        fn dl(&self) -> &super::dl_rules::DlRun {
            unreachable!()
        }
    }
    let _ = root_pred_of_admitted::<NoSink>(
        ix,
        st,
        e,
        u,
        PredClause::Ref(c),
        fixed,
        found,
        None,
        Some(lits),
        include_selected,
    );
}

#[allow(clippy::too_many_arguments)]
fn root_pred_of_admitted<S: Sink>(
    ix: &Index,
    st: &State,
    e: Ex,
    u: u32,
    clause: PredClause<'_>,
    fixed: Option<(Lit, &Side)>,
    found: &mut Found,
    mut guard: Option<&mut Guard<'_, S>>,
    lits_fallback: Option<&super::dl_clause::Lits>,
    sel: bool,
) -> bool {
    use super::dl_clause::{RY, X as KX};
    use std::mem::size_of;

    found.rule = "rpredc";
    let dx = dix(ix);
    let inv = inv_of(ix, dx);
    let f = RTerm::Fc(e, u);
    let at = RTerm::C(u);
    let map = |t: RTerm| match t {
        RTerm::X => Some(f),
        RTerm::Y => Some(at),
        RTerm::C(_) => Some(t),
        _ => None,
    };
    let map_head_xl = |v: XLit| match v {
        XLit::Atom(a, b) => map(b).map(|b| XLit::Atom(a, b)),
        XLit::Role(r, a, b) => map(a).zip(map(b)).map(|(a, b)| XLit::Role(r, a, b)),
        XLit::Eq(a, b) => map(a).zip(map(b)).map(|(a, b)| XLit::Eq(a, b)),
        XLit::Ne(a, b) => map(a).zip(map(b)).map(|(a, b)| XLit::Ne(a, b)),
    };
    enum Need {
        Atom(Lit),
        Role(Role),
    }
    let role_of = |lits: &super::dl_clause::Lits, p: Lit| match lits.view(p, inv) {
        XLit::Role(t, a, b) if a == at && b == f => Some(t),
        XLit::Role(t, a, b) if a == f && b == at => dx.inv(ix, t),
        _ => None,
    };
    let fits = |lits: &super::dl_clause::Lits, n: &Need, p: Lit| match n {
        Need::Atom(k) => *k == p,
        Need::Role(s) => role_of(lits, p).is_some_and(|t| dx.sub(ix, t, *s)),
    };

    // Pass 0 (zero allocations): validate body/head, count `ground_len`, `head_len`,
    // `need_len`, and verify `fixed` fits at least one body place. Uses `lits.get` for
    // body atoms so uninterned atoms short-circuit with zero `Lits` growth.
    let (ground_len, head_len, need_len, c_head_len) = {
        let (lits, c) = resolve_pred_clause(&guard, lits_fallback, clause);
        let mut ground_len = 0usize;
        let mut need_len = 0usize;
        let mut any_fit = fixed.is_none();
        for &l in c.body() {
            match l.kind() {
                KX => {
                    let Some(k) = lits.get(XLit::Atom(l.atom(), f), inv) else {
                        return true;
                    };
                    if let Some((p, _)) = fixed
                        && k == p
                    {
                        any_fit = true;
                    }
                    need_len += 1;
                }
                RY => {
                    if let Some((p, _)) = fixed
                        && role_of(lits, p).is_some_and(|t| dx.sub(ix, t, l.atom()))
                    {
                        any_fit = true;
                    }
                    need_len += 1;
                }
                XL if lits.view(l, inv).is_ground() => ground_len += 1,
                _ => return true,
            }
        }
        if !any_fit {
            return true;
        }
        let mut head_len = 0usize;
        for &l in c.head() {
            let v = lits.view(l, inv);
            if v.is_ground() && dl(st).is_some_and(|x| x.store.holds_unit(l, false)) {
                return true;
            }
            let Some(w) = map_head_xl(v) else {
                return true;
            };
            match w {
                XLit::Eq(a, b) if a == b => return true,
                XLit::Ne(a, b) if a == b => {}
                _ => head_len += 1,
            }
        }
        (ground_len, head_len, need_len, c.head().len())
    };

    let Some(base_bytes) = side_exact_bytes(ground_len, head_len) else {
        if let Some(g) = guard.as_deref_mut() {
            g.speculative_overflow();
        }
        return false;
    };

    let for_each_need =
        |lits: &super::dl_clause::Lits, c: &Clause, cb: &mut dyn FnMut(usize, Need) -> bool| {
            let mut idx = 0usize;
            for &l in c.body() {
                let item = match l.kind() {
                    KX => Need::Atom(
                        lits.get(XLit::Atom(l.atom(), f), inv)
                            .expect("validated in pass 0"),
                    ),
                    RY => Need::Role(l.atom()),
                    _ => continue,
                };
                if !cb(idx, item) {
                    return;
                }
                idx += 1;
            }
        };

    type RolePartnerCb<'a> = dyn FnMut(&[Lit], &[Lit], Option<Lit>) -> bool + 'a;
    let for_each_role_partner =
        |lits: &super::dl_clause::Lits, s: Role, cb: &mut RolePartnerCb<'_>| -> bool {
            let Some(x) = dl(st) else { return true };
            let Some(t) = x.store.terms.as_deref() else {
                return true;
            };
            for &i in t.any.get(&f).into_iter().flatten() {
                let sc = &x.store.clauses[i as usize];
                if x.store.is_dead(i as usize) {
                    continue;
                }
                for &m in x.store.maxima(i) {
                    if role_of(lits, m).is_some_and(|rt| dx.sub(ix, rt, s))
                        && !cb(sc.c.body(), sc.c.head(), Some(m))
                    {
                        return false;
                    }
                }
            }
            true
        };

    let empty_side = unit();
    let emit_place = |fixed_place: Option<(usize, &Side)>,
                      found: &mut Found,
                      guard: &mut Option<&mut Guard<'_, S>>|
     -> bool {
        // Pass 1 (zero allocations): count borrowed partners and exact bytes.
        let (prod_bytes, prune_scratch, empty_pos) = {
            let (lits, c) = resolve_pred_clause(guard, lits_fallback, clause);
            let Some(mut lists_bytes) = need_len.checked_mul(size_of::<Vec<Side>>()) else {
                if let Some(g) = guard.as_deref_mut() {
                    g.speculative_overflow();
                }
                return false;
            };
            let mut max_list_len = 0usize;
            let mut empty_pos = false;
            let mut overflow = false;
            for_each_need(lits, c, &mut |j, n| {
                let mut count = 0usize;
                let mut sides_bytes = 0usize;
                if let Some((k, prem)) = fixed_place
                    && j == k
                {
                    count = 1;
                    let Some(b) = side_exact_bytes(prem.0.len(), prem.1.len()) else {
                        overflow = true;
                        return false;
                    };
                    sides_bytes = b;
                } else {
                    let mut acc = |pb: &[Lit], ph: &[Lit], without: Option<Lit>| -> bool {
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
                    match n {
                        Need::Atom(k) => {
                            for_each_partner_of(st, k, sel, &mut acc);
                        }
                        Need::Role(s) => {
                            for_each_role_partner(lits, s, &mut acc);
                        }
                    }
                    if overflow {
                        return false;
                    }
                }
                if count == 0 {
                    empty_pos = true;
                    return false;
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
            if overflow {
                if let Some(g) = guard.as_deref_mut() {
                    g.speculative_overflow();
                }
                return false;
            }
            if empty_pos {
                (0, 0, true)
            } else {
                let Some(prod_bytes) = lists_bytes.checked_add(base_bytes) else {
                    if let Some(g) = guard.as_deref_mut() {
                        g.speculative_overflow();
                    }
                    return false;
                };
                let prune_scratch = if max_list_len < 2 {
                    0
                } else {
                    let Some(ps) = max_list_len.checked_mul(PRUNE_SCRATCH_ELEM) else {
                        if let Some(g) = guard.as_deref_mut() {
                            g.speculative_overflow();
                        }
                        return false;
                    };
                    ps
                };
                (prod_bytes, prune_scratch, false)
            }
        };
        if empty_pos {
            return true;
        }
        if let Some(g) = guard.as_deref_mut()
            && !found.reserve_prod_admitted(prod_bytes, prune_scratch, 0, g)
        {
            return false;
        }
        // Pass 2 (post-admission): build exact-capacity `(ground, head)` and `lists`.
        let mut ground = Vec::with_capacity(ground_len);
        {
            let (lits, c) = resolve_pred_clause(guard, lits_fallback, clause);
            for &l in c.body() {
                if l.kind() == XL && lits.view(l, inv).is_ground() {
                    ground.push(l);
                }
            }
        }
        let mut head = Vec::with_capacity(head_len);
        for idx in 0..c_head_len {
            let w = {
                let (lits, c) = resolve_pred_clause(guard, lits_fallback, clause);
                map_head_xl(lits.view(c.head()[idx], inv)).expect("validated in pass 0")
            };
            let made = match guard.as_deref_mut() {
                Some(g) => {
                    let Some(m) = lit_admitted(ix, g, w) else {
                        drop(ground);
                        drop(head);
                        g.release_to(found.held_bytes());
                        return false;
                    };
                    m
                }
                None => lits_fallback.expect("lits fallback").lit(w, inv),
            };
            if let Made::Lit(m) = made {
                head.push(m);
            }
        }
        let mut lists = Vec::with_capacity(need_len);
        {
            let (lits, c) = resolve_pred_clause(guard, lits_fallback, clause);
            for_each_need(lits, c, &mut |j, n| {
                if let Some((k, prem)) = fixed_place
                    && j == k
                {
                    lists.push(vec![(prem.0.clone(), prem.1.clone())]);
                } else {
                    let mut count = 0usize;
                    let mut count_cb = |_: &[Lit], _: &[Lit], _: Option<Lit>| {
                        count += 1;
                        true
                    };
                    match n {
                        Need::Atom(k) => {
                            for_each_partner_of(st, k, sel, &mut count_cb);
                        }
                        Need::Role(s) => {
                            for_each_role_partner(lits, s, &mut count_cb);
                        }
                    }
                    let mut v = Vec::with_capacity(count);
                    let mut push_cb = |pb: &[Lit], ph: &[Lit], without: Option<Lit>| {
                        v.push(merge_parts(&empty_side, pb, ph, without, None));
                        true
                    };
                    match n {
                        Need::Atom(k) => {
                            for_each_partner_of(st, k, sel, &mut push_cb);
                        }
                        Need::Role(s) => {
                            for_each_role_partner(lits, s, &mut push_cb);
                        }
                    }
                    lists.push(v);
                }
                true
            });
        }
        let base = (ground, head);
        debug_assert_eq!(
            super::dl_rules::prod_inner_bytes(lists.capacity(), &lists, &base),
            prod_bytes
        );
        found.products(lists, base);
        if let Some(g) = guard.as_deref_mut() {
            g.release_to(found.held_bytes());
        }
        true
    };
    match fixed {
        None => emit_place(None, found, &mut guard),
        Some((p, prem)) => {
            for k in 0..need_len {
                let mut matches_k = false;
                {
                    let (lits, c) = resolve_pred_clause(&guard, lits_fallback, clause);
                    for_each_need(lits, c, &mut |j, n| {
                        if j == k {
                            matches_k = fits(lits, &n, p);
                            return false;
                        }
                        true
                    });
                }
                if !matches_k {
                    continue;
                }
                if !emit_place(Some((k, prem)), found, &mut guard) {
                    return false;
                }
            }
            true
        }
    }
}

/// The filtered marker return of items 1231 and 1250. Differential tests can
/// override the repair bits for their calling thread.
pub(super) fn marker_repair(on: bool) -> u8 {
    #[cfg(test)]
    if let Some(mode) = MARKER_TEST.with(|mode| mode.get()) {
        return mode;
    }
    if on { MREPAIR_ON | MREPAIR_CF } else { 0 }
}

#[cfg(test)]
thread_local! {
    static MARKER_TEST: std::cell::Cell<Option<u8>> = const { std::cell::Cell::new(None) };
}

/// Install or clear the repair and diagnostic overrides for a differential test.
#[cfg(test)]
pub(super) fn marker_test_mode(mode: u8, diag: bool) {
    MARKER_TEST.with(|test| test.set((mode != 0).then_some(mode)));
    MARKER_DIAG_TEST.with(|test| test.set(diag.then_some(true)));
}

/// M-send in the context `me`, other than the root, on its new premise `prem` whose maximal
/// literal `l` is a ground trigger of a processed clause other than a marker: the context
/// tells the root once that it holds l, and the root sends l's marker to the contexts
/// registered for l's constants. The premise also meets the clauses the root returned
/// with l in their bodies (M-return's late premise, [`m_late`]). It is false when a stop of
/// the run cut the replay off, which marks the store interrupted.
fn m_note<S: Sink>(
    ix: &Index,
    root: Ex,
    me: Ex,
    st: &mut State,
    l: Lit,
    prem: &Side,
    out: &mut S,
) -> bool {
    if m_stopped(st, out) {
        return false;
    }
    let Some(x) = ds_admit(st, out) else {
        return false;
    };
    if root_admit(x, out).is_none() {
        x.store.interrupted = true;
        return false;
    }
    let Some(mut m) = mrep_admit(x, out) else {
        x.store.interrupted = true;
        return false;
    };
    match RootSt::ins_admit(&mut m.mheld, l, out) {
        Some(true) => match m.tab.defer_unit(l, me, out) {
            Some(true) => {}
            Some(false) => {
                out.dl().count_mrepair(1);
                out.worked(1);
                out.send(root, Concl::RMark(me, l.xid()));
            }
            None => {
                x.store.interrupted = true;
                return false;
            }
        },
        Some(false) => {}
        None => {
            x.store.interrupted = true;
            return false;
        }
    }
    // the replay below drains its products through the context's rules, which can take
    // the state again
    drop(m);
    // M-return-cf's test of the premise's body reads each of its literals through the
    // replay's meter
    let meter = Meter::checks();
    if let Some(cf) = cf_of(ix, out) {
        let out: &S = out;
        match ground_body_with(cf, &prem.0, &mut |n| meter.read(n, out)) {
            None => {
                mark_interrupted(st);
                return false;
            }
            Some(true) => return true,
            Some(false) => {}
        }
    }
    m_late(ix, st, l, prem, &meter, out)
}

/// M-return's late premise `prem`, whose maximal literal is `l`: the clauses the root
/// returned with l in their bodies are resolved with it in batches, each drained before the
/// next is made, so that the many returns of a literal are never prepared whole. A batch
/// closes after [`M_POLL`] returns or once its products hold [`RECORD_SLACK`] bytes. Each
/// return's premise lists are read through `meter`, which [`m_note`] also reads the
/// premise's body through, one meter for the whole replay, and admitted
/// before they are built ([`ret_found`]), and [`m_flush`] checks the run's bounds before it
/// drains a batch. A stop, a refusal or a drain that stopped ends the replay with the store
/// interrupted, as [`drain`] leaves it, and the function is false. The conclusions are
/// charged as `drain` charges them, and the tables of a product that is not ground are
/// charged by the product as they grow.
fn m_late<S: Sink>(
    ix: &Index,
    st: &mut State,
    l: Lit,
    prem: &Side,
    meter: &Meter,
    out: &mut S,
) -> bool {
    let mut guard = Guard::new(out);
    let mut batch = Found::default();
    batch.rule = "mret";
    let mut since = 0;
    for k in 0.. {
        if st.bottom {
            return true;
        }
        let Some(cid) = dl(st)
            .and_then(|x| {
                mrep_peek(x, &guard, |m| {
                    m.rets.get(&l).and_then(|v| v.get(k).copied())
                })
            })
            .flatten()
        else {
            break;
        };
        let c = guard.dl().table.get(cid).clone();
        if !ret_found(ix, st, &c, Some((l, prem)), meter, &mut batch, &mut guard) {
            drop(batch);
            guard.release_to(0);
            mark_interrupted(st);
            return false;
        }
        since += 1;
        if since >= M_POLL || batch.held_bytes() >= RECORD_SLACK {
            since = 0;
            if !m_flush(ix, st, &mut batch, meter, &mut guard) {
                return false;
            }
        }
    }
    since == 0 || m_flush(ix, st, &mut batch, meter, &mut guard)
}

/// Drains a batch whose held bytes `guard` holds admitted, after a check of the run's
/// bounds, and releases them, false when the run stopped.
fn m_flush<S: Sink>(
    ix: &Index,
    st: &mut State,
    batch: &mut Found,
    meter: &Meter,
    guard: &mut Guard<'_, S>,
) -> bool {
    let b = std::mem::take(batch);
    // The next batch's products keep the rule of this one, M-return's in a replay.
    batch.rule = b.rule;
    guard.release_to(b.held_bytes());
    if !guard.go_on() {
        drop(b);
        guard.release_to(0);
        ds(st).store.interrupted = true;
        return false;
    }
    let was = ds(st).store.interrupted;
    super::dl_rules::drain_admitted_metered(ix, st, b, meter, guard);
    guard.release_to(0);
    was || !ds(st).store.interrupted
}

/// The repair's pair set: the root reaches the context `me` by successors, from a
/// predecessor that it reaches. The context tells the root, which sends it the markers of
/// the held literals over the constants it registered for, and tells its successors in
/// turn. In the root, the message is a context's, `e`, that the root now reaches.
pub fn rreach<S: Sink>(ix: &Index, me: Ex, st: &mut State, e: Ex, out: &mut S) -> bool {
    let Some(root) = dix(ix).root else {
        return false;
    };
    if m_stopped(st, out) {
        return false;
    }
    if me == root {
        let bottom = st.bottom;
        let Some(x) = ds_admit(st, out) else {
            return false;
        };
        if root_admit(x, out).is_none() {
            x.store.interrupted = true;
            return false;
        }
        let Some(mut m) = mrep_admit(x, out) else {
            x.store.interrupted = true;
            return false;
        };
        match RootSt::ins_admit(&mut m.reach_set, e, out) {
            Some(true) => {}
            Some(false) => return false,
            None => {
                x.store.interrupted = true;
                return false;
            }
        }
        if bottom {
            return true;
        }
        // the registrations that waited for the reach are replayed once, and the ones
        // that come later go to the context as they come ([`register`]). Empty the slot in
        // place instead of removing the key so `regs` stays append-only with no hashbrown
        // tombstones. Declare `credit` before `us` so LIFO drop always frees `us` before
        // crediting its retained capacity back on both normal return and callback unwind.
        let mut credit = CreditGuard::new(out, 0);
        let us = m.regs.get_mut(&e).map(std::mem::take).unwrap_or_default();
        credit.arm(us.capacity() * std::mem::size_of::<u32>());
        m_registered(x, Some(&*m), e, &us, &mut credit);
        return true;
    }
    let Some(x) = ds_admit(st, out) else {
        return false;
    };
    if root_admit(x, out).is_none() {
        x.store.interrupted = true;
        return false;
    }
    let Some(mut m) = mrep_admit(x, out) else {
        x.store.interrupted = true;
        return false;
    };
    if m.reached {
        return false;
    }
    m.reached = true;
    // the successors take the state again in [`m_tell`]
    drop(m);
    out.send(root, Concl::RReach(me));
    out.dl().count_mrepair(1);
    out.worked(1);
    for (k, w) in successors(ix, st).into_iter().enumerate() {
        if !m_poll(k, st, out) {
            break;
        }
        m_tell(st, w, out);
    }
    true
}

/// A context that the root reaches tells its successor `w` so, once.
fn m_tell<S: Sink>(st: &mut State, w: Ex, out: &mut S) {
    let Some(x) = ds_admit(st, out) else { return };
    if root_admit(x, out).is_none() {
        x.store.interrupted = true;
        return;
    }
    let Some(mut m) = mrep_admit(x, out) else {
        x.store.interrupted = true;
        return;
    };
    match RootSt::ins_admit(&mut m.told, w, out) {
        Some(true) => {
            out.send(w, Concl::RReach(TOP));
            out.dl().count_mrepair(1);
            out.worked(1);
        }
        Some(false) => {}
        None => x.store.interrupted = true,
    }
}

/// The repair's handlers take no notice once the run has stopped, which ends it without a
/// claim: the context's store, when it has one, is interrupted, as [`drain`] leaves it, and
/// the handler makes nothing, so that a stopped run's queued messages cost no more than
/// this test.
fn m_stopped<S: Sink>(st: &mut State, out: &S) -> bool {
    if !out.stopped() {
        return false;
    }
    st.interrupted = true;
    if let Some(x) = st.extra.as_mut().and_then(|x| x.dl.as_deref_mut()) {
        x.store.interrupted = true;
    }
    true
}

/// Counts reads during experimental merge and split scans. The scan charges one conclusion
/// per [`WORK_READS`] reads and checks the run's bounds every [`M_SCAN`] reads.
#[cfg(test)]
pub(crate) struct Scan(usize);

#[cfg(test)]
impl Scan {
    /// Counts `n` reads, false when a check of the bounds stopped the scan.
    fn read<S: Sink>(&mut self, n: usize, out: &mut S) -> bool {
        let before = self.0 / M_SCAN;
        self.0 += n;
        let polls = self.0 / M_SCAN - before;
        if polls == 0 {
            return true;
        }
        let charge = polls * (M_SCAN / WORK_READS);
        out.dl().count_mrepair(charge);
        out.worked(charge);
        out.go_on()
    }

    /// Charges the reads since the last check.
    fn end<S: Sink>(self, out: &mut S) {
        let charge = self.0 % M_SCAN / WORK_READS;
        out.dl().count_mrepair(charge);
        out.worked(charge);
    }

    /// Charges every unbilled work unit accumulated in `self.0` and keeps only the
    /// remainder below `WORK_READS`, for scans whose poll callback charges and reduces
    /// `self.0` directly rather than going through [`Scan::read`].
    fn charge_pending<S: Sink>(&mut self, out: &mut S) {
        let work = self.0 / WORK_READS;
        if work > 0 {
            out.worked(work);
            self.0 %= WORK_READS;
        }
    }
}

/// The repair's sends poll the run's bounds after every [`M_POLL`] of them, as a rule whose
/// one inference sends many messages does: `k` counts the loop's sends. A stop ends the
/// loop and marks the context's store interrupted, as [`drain`] does. It comes only when the
/// run has stopped or an activation of a run in steps is past the bound, which both end the
/// run without a claim, so a send left undone never hides behind a complete answer.
fn m_poll<S: Sink>(k: usize, st: &mut State, out: &mut S) -> bool {
    let go = if k == 0 {
        // the first send of a loop tests the stop without a check of the bounds
        !out.stopped()
    } else {
        !k.is_multiple_of(M_POLL) || out.sent_go_on()
    };
    if go {
        return true;
    }
    ds(st).store.interrupted = true;
    false
}

/// The sends between two polls of the run's bounds in the repair's loops.
const M_POLL: usize = 64;

/// The reads between two polls of the run's bounds in the repair's scans.
#[cfg(test)]
const M_SCAN: usize = 1024;

/// Makes the repair's state of a context with its first use, and counts it.
#[cfg(test)]
fn mrep_new<S: Sink>(x: &mut DlSt, out: &S) {
    if x.mslot == 0 {
        out.dl().grow(std::mem::size_of::<MRep>());
        let tab = out.dl().mtab.get_or_init(Default::default).clone();
        let mut slots = tab.slots.lock();
        slots.push(Some(Box::default()));
        x.mslot = slots.len() as u32;
    }
}

/// The context's state for the rules at the constants and its repair state, made with
/// their first use, for tests that fill them: the repair state is taken out of its slot
/// until it is dropped.
#[cfg(test)]
fn mtest<'a, S: Sink>(st: &'a mut State, out: &S) -> (&'a mut RootSt, MHeld) {
    let x = ds(st);
    mrep_new(x, out);
    let m = mrep_get(x, out).expect("made above");
    (root_of(x, out), m)
}

/// [`m_registered`] with the context's repair state taken for it, for tests.
#[cfg(test)]
fn m_registered_t<S: Sink>(st: &mut State, v: Ex, new: &[u32], out: &mut S) {
    let x = ds(st);
    let m = mrep_get(x, out);
    m_registered(x, m.as_deref(), v, new, out);
}

/// [`root_unit`] with the root's repair state read in its slot, for tests.
#[cfg(test)]
fn root_unit_t<S: Sink>(x: &DlSt, out: &S, l: Lit) -> bool {
    mrep_peek(x, out, |m| root_unit(x, m, l)).unwrap_or(false)
}

/// Whether the ground literal `l` is a live unit of the root, by the index of units that
/// [`m_offer`] keeps in the root's repair state `m`.
fn root_unit(x: &DlSt, m: &MRep, l: Lit) -> bool {
    m.units
        .get(&l)
        .is_some_and(|v| v.iter().any(|&i| !x.store.is_dead(i as usize)))
}

/// The root sends the marker of `l` to the context `d`, once. Returns `false` if pre-admission
/// refused the marker-tracking table growth.
fn m_fwd<S: Sink>(r: &mut RootSt, d: Ex, l: Lit, out: &mut S) -> bool {
    let xid = l.xid();
    let position = r.ground_positions.get(&xid).copied();
    match r.record_ground_send(d, xid, position, out) {
        Some(true) => {
            out.send(d, Concl::HypL(xid));
            out.dl().count_mrepair(1);
            out.worked(1);
            out.dl().mcount[1].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            true
        }
        Some(false) => true,
        None => false,
    }
}

/// The table id of the root's processed clause `i`, which a returned clause keeps whether
/// or not it was subsumed since, since it holds in every model either way.
fn ret_id<S: Sink>(x: &mut DlSt, i: u32, out: &mut S) -> Option<u32> {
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

/// Records a root notice once. `us` indexes literals that can still send a marker
/// for later registrations. A deferred unit restored for a return needs no such index.
fn record_holder<S: Sink>(m: &mut MRep, h: Ex, l: Lit, us: &[u32], out: &mut S) -> Option<bool> {
    if m.hold_set.contains(&(h, l)) {
        return Some(false);
    }
    let first = !m.holders.contains_key(&l);
    let Some(bound) = (|| {
        let mut b = set_insert_bound(&m.hold_set, &(h, l))?;
        b = b.checked_add(map_vec_push_bound(&m.holders, &l)?)?;
        if first {
            b = b.checked_add(map_vec_push_keys_bound(&m.held_at, us)?)?;
        }
        Some(b)
    })() else {
        out.speculative_overflow();
        return None;
    };
    if bound > 0 && !out.admit_dl(bound) {
        return None;
    }
    let mut delta = set_insert_delta(&mut m.hold_set, (h, l)).unwrap_or(0)
        + map_vec_push_dedup(&mut m.holders, l, h);
    if first {
        for &u in us {
            delta += map_vec_push_dedup(&mut m.held_at, u, l.xid());
        }
    }
    if bound > 0 {
        out.commit_dl(bound, delta);
    }
    Some(true)
}

/// Closes deferral for a body literal and records every holder before the first
/// return body that mentions it is matched. Later holders queue ordinary notices.
fn demand_unit_notices<S: Sink>(m: &mut MHeld, l: Lit, scan: &Meter, out: &mut S) -> bool {
    let mut credit = CreditGuard::new(out, 0);
    let held = m
        .tab
        .deferred_units
        .lock()
        .get_mut(&l)
        .and_then(Option::take);
    let Some(held) = held else { return true };
    credit.arm(held.capacity() * std::mem::size_of::<Ex>());
    if credit.stopped() {
        return false;
    }
    for &holder in &held {
        if !scan.read_mut(1, &mut credit) || record_holder(m, holder, l, &[], &mut credit).is_none()
        {
            return false;
        }
    }
    !credit.stopped()
}

/// The root takes M-send's notice that the context `h` holds the ground literal `xid`:
/// the contexts registered for one of its constants take its marker, unless it is a live
/// unit of the root, which they take as a fact already, and `h` takes the root's clauses
/// whose ground bodies it now holds every literal of (M-return).
pub fn rmark<S: Sink>(ix: &Index, st: &mut State, h: Ex, xid: u32, out: &mut S) -> bool {
    if st.bottom || m_stopped(st, out) {
        return false;
    }
    let dx = dix(ix);
    let Some(root) = dx.root else { return false };
    let l = Lit::xl(xid);
    let mut us = Vec::new();
    consts(out.dl().lits.view(l, inv_of(ix, dx)), &mut us);
    us.sort_unstable();
    us.dedup();
    let mode = out.dl().mrepair;
    let Some(x) = ds_admit(st, out) else {
        return false;
    };
    if root_admit(x, out).is_none() {
        x.store.interrupted = true;
        return false;
    }
    let Some(mut m) = mrep_admit(x, out) else {
        x.store.interrupted = true;
        return false;
    };
    let first_eq = super::dl_rules::select_ground()
        && !m.holders.contains_key(&l)
        && body_eq::Descent::new(l, out.dl().lits.view(l, inv_of(ix, dx))).is_some();
    match record_holder(&mut m, h, l, &us, out) {
        Some(true) => {}
        Some(false) => return false,
        None => {
            x.store.interrupted = true;
            return false;
        }
    }
    out.dl().mcount[0].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let unit = mode & MREPAIR_UNITS == 0 && root_unit(x, &m, l);
    if first_eq && !unit {
        out.me(Concl::HypL(xid));
    }
    if !unit {
        // the destinations, admitted before they are listed
        let r = x.root.as_deref().expect("made above");
        let n: usize = us.iter().map(|u| r.edges.get(u).map_or(0, Vec::len)).sum();
        let bytes = n * std::mem::size_of::<Ex>();
        let mut cut = false;
        {
            let mut guard = Guard::new(out);
            if !guard.reserve_add(bytes) {
                x.store.interrupted = true;
                return true;
            }
            // the registrations are read as a scan, charged and polled, and the destinations
            // are built in the capacity admitted for them
            let r = x.root.as_deref_mut().expect("made above");
            let scan = Meter::new(Bill::Repair);
            let mut to: Vec<Ex> = Vec::with_capacity(n);
            'scan: for u in &us {
                for &d in r.edges.get(u).into_iter().flatten() {
                    if !scan.read_mut(1, &mut guard) {
                        cut = true;
                        break 'scan;
                    }
                    if d != root
                        && (d != h || mode & MREPAIR_HOLDER != 0)
                        && (mode & MREPAIR_WIDE != 0 || m.reach_set.contains(&d))
                    {
                        to.push(d);
                    }
                }
            }
            scan.end(&mut guard);
            if !cut {
                to.sort_unstable();
                to.dedup();
                for (k, d) in to.into_iter().enumerate() {
                    if k > 0 && k.is_multiple_of(M_POLL) && !guard.sent_go_on() {
                        cut = true;
                        break;
                    }
                    if !m_fwd(r, d, l, &mut guard) {
                        cut = true;
                        break;
                    }
                }
            }
        }
        if cut {
            x.store.interrupted = true;
            return true;
        }
    }
    if mode & MREPAIR_NO_RETURN != 0 {
        return true;
    }
    // the returns: the root's clauses with l in the body whose other body literals h
    // holds, their ids admitted before they are listed and the scan charged and polled
    let g = m.gbody.get(&l).map_or(0, Vec::len);
    let bytes = g * 4;
    let mut guard = Guard::new(out);
    if !guard.reserve_add(bytes) {
        x.store.interrupted = true;
        return true;
    }
    let scan = Meter::new(Bill::Repair);
    let mut ids: Vec<u32> = Vec::with_capacity(g);
    let mut cut = false;
    'scan: for &i in m.gbody.get(&l).into_iter().flatten() {
        let mut all = true;
        for &b in x.store.clauses[i as usize].c.body() {
            // each body literal checked is a read
            if !scan.read_mut(1, &mut guard) {
                cut = true;
                break 'scan;
            }
            if b != l && !m.hold_set.contains(&(h, b)) {
                all = false;
                break;
            }
        }
        if all {
            ids.push(i);
        }
    }
    scan.end(&mut guard);
    if cut {
        x.store.interrupted = true;
        ids.clear();
    }
    for (k, i) in ids.into_iter().enumerate() {
        if !m_poll(k, st, &mut guard) {
            break;
        }
        let Some(cid) = ret_id(ds(st), i, &mut guard) else {
            break;
        };
        guard.send(h, Concl::RRet(cid));
        guard.dl().count_mrepair(1);
        guard.worked(1);
        guard.dl().mcount[2].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }
    true
}

/// The root registered the context `v` for the constants `new`: v takes the markers of the
/// literals over them that a context other than v holds, unless they are live units.
fn m_registered<S: Sink>(x: &mut DlSt, m: Option<&MRep>, v: Ex, new: &[u32], out: &mut S) {
    let mode = out.dl().mrepair;
    if mode & MREPAIR_NO_REPLAY != 0 {
        return;
    }
    if out.stopped() {
        x.store.interrupted = true;
        return;
    }
    let Some(m) = m.filter(|_| x.root.is_some()) else {
        return;
    };
    // the held literals over the constants, admitted before they are listed; the sizing,
    // the listing and the sends are read as one scan, a read per constant and per pair
    let scan = Meter::new(Bill::Repair);
    let mut n = 0;
    let mut cut = false;
    for u in new {
        if !scan.read_mut(1, out) {
            cut = true;
            break;
        }
        n += m.held_at.get(u).map_or(0, Vec::len);
    }
    if cut {
        scan.end(out);
        x.store.interrupted = true;
        return;
    }
    let bytes = n * std::mem::size_of::<(u32, u32)>();
    let mut guard = Guard::new(out);
    if !guard.reserve_add(bytes) {
        scan.end(&mut guard);
        x.store.interrupted = true;
        return;
    }
    let mut ls: Vec<(u32, u32)> = Vec::with_capacity(n);
    'list: for &u in new {
        if !scan.read_mut(1, &mut guard) {
            cut = true;
            break;
        }
        for &i in m.held_at.get(&u).into_iter().flatten() {
            if !scan.read_mut(1, &mut guard) {
                cut = true;
                break 'list;
            }
            ls.push((i, u));
        }
    }
    if cut {
        ls.clear();
    }
    ls.sort_unstable();
    ls.dedup_by_key(|p| p.0);
    for (k, (i, _)) in ls.into_iter().enumerate() {
        if (k > 0 && k.is_multiple_of(M_POLL) && !guard.sent_go_on())
            || !scan.read_mut(1, &mut guard)
        {
            cut = true;
            break;
        }
        let l = Lit::xl(i);
        let held = m.holders.get(&l).is_some_and(|hs| {
            hs.iter().any(|&h| h != v) || (mode & MREPAIR_HOLDER != 0 && !hs.is_empty())
        });
        if !held || (mode & MREPAIR_UNITS == 0 && root_unit(x, m, l)) {
            continue;
        }
        if !m_fwd(x.root.as_deref_mut().expect("read above"), v, l, &mut guard) {
            cut = true;
            break;
        }
    }
    scan.end(&mut guard);
    if cut {
        x.store.interrupted = true;
    }
}

/// M-return in the root: a processed clause `c` whose body is ground triggers goes to each
/// context that holds every body literal, and is listed under its body literals for the
/// holders that come later. The head may be empty, so a denial returns too.
fn m_offer<S: Sink>(ix: &Index, st: &mut State, id: u32, c: &Clause, out: &mut S) {
    let mode = out.dl().mrepair;
    if mode & MREPAIR_ON == 0 || st.bottom || m_stopped(st, out) {
        return;
    }
    if c.body().is_empty() {
        // a unit of the root, for [`root_unit`]
        if let &[l] = c.head()
            && l.kind() == XL
        {
            let Some(x) = ds_admit(st, out) else { return };
            if root_admit(x, out).is_none() {
                x.store.interrupted = true;
                return;
            }
            let Some(mut m) = mrep_admit(x, out) else {
                x.store.interrupted = true;
                return;
            };
            if !RootSt::push_admit(&mut m.units, l, id, out)
                || (mode & MREPAIR_UNITS == 0
                    && !x.store.interrupted
                    && !x.store.is_dead(id as usize)
                    && !m.gbody.contains_key(&l)
                    && ground_trigger(out.dl().lits.view(l, inv_of(ix, dix(ix))))
                    && !m.tab.open_unit(l, out))
            {
                x.store.interrupted = true;
            }
        }
        return;
    }
    if mode & MREPAIR_NO_RETURN != 0 {
        return;
    }
    // the index of the clause and its holders are read through one meter (item 1280), a
    // read for each body literal tested, indexed and compared, which charges nothing, and
    // the scan of the holders, which is charged as the repair's scans are
    let scan = Meter::new(Bill::Repair);
    let inv = inv_of(ix, dix(ix));
    for &l in c.body() {
        if !scan.read(1, &*out) {
            mark_interrupted(st);
            return;
        }
        if !(l.kind() == XL && ground_trigger(out.dl().lits.view(l, inv))) {
            return;
        }
    }
    let Some(x) = ds_admit(st, out) else { return };
    if root_admit(x, out).is_none() {
        x.store.interrupted = true;
        return;
    }
    let Some(mut m) = mrep_admit(x, out) else {
        x.store.interrupted = true;
        return;
    };
    for &l in c.body() {
        if !scan.read_mut(1, out) || !demand_unit_notices(&mut m, l, &scan, out) {
            scan.end(out);
            x.store.interrupted = true;
            return;
        }
    }
    let Some(gbody_bound) =
        map_vec_push_keys_bound_with(&m.gbody, c.body(), || scan.read(1, &*out))
    else {
        x.store.interrupted = true;
        return;
    };
    let Some(gbody_bound) = gbody_bound else {
        out.speculative_overflow();
        x.store.interrupted = true;
        return;
    };
    if gbody_bound > 0 && !out.admit_dl(gbody_bound) {
        x.store.interrupted = true;
        return;
    }
    // the index grows by the body once it is admitted, and a check that stops the scan
    // leaves the rest of the body unindexed, in a store that the stop interrupts, with
    // what the index grew by committed
    let mut gbody_delta = 0usize;
    let mut go = true;
    for &l in c.body() {
        if !scan.read(1, &*out) {
            go = false;
            break;
        }
        gbody_delta += map_vec_push_dedup(&mut m.gbody, l, id);
    }
    if gbody_bound > 0 {
        out.commit_dl(gbody_bound, gbody_delta);
    }
    if !go {
        x.store.interrupted = true;
        return;
    }
    // the holders of the body literal with the fewest, admitted before they are listed,
    // and the scan of the others' charged and polled
    let len = |l: &Lit| m.holders.get(l).map_or(0, Vec::len);
    let mut first = c.body()[0];
    for &l in c.body() {
        if !scan.read(1, &*out) {
            x.store.interrupted = true;
            return;
        }
        if len(&l) < len(&first) {
            first = l;
        }
    }
    let cap = len(&first);
    let bytes = cap * std::mem::size_of::<Ex>();
    let mut guard = Guard::new(out);
    if !guard.reserve_add(bytes) {
        x.store.interrupted = true;
        return;
    }
    let mut hs: Vec<Ex> = Vec::with_capacity(cap);
    let mut cut = false;
    'scan: for &h in m.holders.get(&first).into_iter().flatten() {
        let mut all = true;
        for &b in c.body() {
            // each body literal checked is a read
            if !scan.read_mut(1, &mut guard) {
                cut = true;
                break 'scan;
            }
            if b != first && !m.hold_set.contains(&(h, b)) {
                all = false;
                break;
            }
        }
        if all {
            hs.push(h);
        }
    }
    scan.end(&mut guard);
    if cut {
        x.store.interrupted = true;
        hs.clear();
    }
    if !hs.is_empty() {
        let Some(cid) = ret_id(x, id, &mut guard) else {
            return;
        };
        for (k, h) in hs.into_iter().enumerate() {
            if !m_poll(k, st, &mut guard) {
                break;
            }
            guard.send(h, Concl::RRet(cid));
            guard.dl().count_mrepair(1);
            guard.worked(1);
            guard.dl().mcount[2].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
    }
}

/// A context other than the root takes a clause the root returned (M-return), once: each
/// choice of one of its processed clauses, other than a marker, with each body literal
/// maximal, resolved with the returned clause on those literals, keeping the premises'
/// bodies and residual heads. The clause is kept under its body literals for the premises
/// that come later. Its index and its premise lists are read through one [`Meter`], and the
/// lists are admitted before they are built ([`ret_found`]). The run's bounds are checked
/// in full before the product is drained, as [`m_flush`] checks them before a late batch,
/// and the product charges its own tables as they grow.
pub fn rret<S: Sink>(ix: &Index, st: &mut State, cid: u32, out: &mut S) -> bool {
    if st.bottom || m_stopped(st, out) {
        return false;
    }
    let Some(x) = ds_admit(st, out) else {
        return false;
    };
    let Some(r) = root_admit(x, out) else {
        x.store.interrupted = true;
        return false;
    };
    if r.seen.contains(&cid) {
        return false;
    }
    let Some(mut m) = mrep_admit(x, out) else {
        x.store.interrupted = true;
        return false;
    };
    let r = x.root.as_deref_mut().expect("made above");
    let c = out.dl().table.get(cid).clone();
    // each body literal sized and indexed is a read of the meter (item 1280)
    let meter = Meter::checks();
    let sized = map_vec_push_keys_bound_with(&m.rets, c.body(), || meter.read(1, &*out));
    let Some(sized) = sized else {
        x.store.interrupted = true;
        return false;
    };
    let Some(bound) = sized.and_then(|b| b.checked_add(set_insert_bound(&r.seen, &cid)?)) else {
        out.speculative_overflow();
        x.store.interrupted = true;
        return false;
    };
    if bound > 0 && !out.admit_dl(bound) {
        x.store.interrupted = true;
        return false;
    }
    let mut delta = set_insert_delta(&mut r.seen, cid).unwrap_or(0);
    // a check that stops the index leaves the rest of the body unindexed, in a store that
    // the stop interrupts, with what the index grew by committed
    let mut go = true;
    for &l in c.body() {
        if !meter.read(1, &*out) {
            go = false;
            break;
        }
        delta += map_vec_push_dedup(&mut m.rets, l, cid);
    }
    if bound > 0 {
        out.commit_dl(bound, delta);
    }
    if !go {
        x.store.interrupted = true;
        return true;
    }
    // the drain below runs the context's rules, which can take the state again
    drop(m);
    // the premise lists are read through the meter and admitted before they are built,
    // and the drain charges the product's tables as they grow (item 1280)
    let mut guard = Guard::new(out);
    let mut found = Found::default();
    found.rule = "mret";
    if !ret_found(ix, st, &c, None, &meter, &mut found, &mut guard) || !guard.go_on() {
        drop(found);
        guard.release_to(0);
        mark_interrupted(st);
        return true;
    }
    drain_admitted(ix, st, found, &mut guard);
    true
}

/// M-return's resolution of the returned clause `c` in a context, pushed to `found`: for
/// each body literal, the context's processed clauses other than markers where it is
/// maximal, selected ones included, or the premise `fixed` for its literal, when `fixed`
/// names one of the body's literals ([`ret_premises`]). The lists are read through `meter`
/// twice, once to size them and once to build them, with each body literal and each
/// literal of a premise that they copy, and admitted through `guard` with the product's
/// push and its pruning's scratch before they are built, as the rooted rules admit their
/// products. The buffer of the lists' sizes is admitted before it is made, and the pruning
/// reads through the meter too. `guard` holds `found`'s held bytes before and after. False
/// when a check of the bounds, a refusal or an overflow stopped the resolution, which
/// leaves `found` as it was.
fn ret_found<S: Sink>(
    ix: &Index,
    st: &State,
    c: &Clause,
    fixed: Option<(Lit, &Side)>,
    meter: &Meter,
    found: &mut Found,
    guard: &mut Guard<'_, S>,
) -> bool {
    use std::mem::size_of;
    let body = c.body();
    if let Some((p, _)) = fixed {
        // the late premise's literal, searched for in the body
        let mut has = false;
        for &l in body {
            if !meter.read(1, &*guard) {
                return false;
            }
            if l == p {
                has = true;
                break;
            }
        }
        if !has {
            return true;
        }
    }
    let Some(counts_bytes) = body.len().checked_mul(size_of::<usize>()) else {
        guard.speculative_overflow();
        return false;
    };
    let Some(live) = found.held_bytes().checked_add(counts_bytes) else {
        guard.speculative_overflow();
        return false;
    };
    if !guard.ensure_admitted(live) {
        guard.release_to(found.held_bytes());
        return false;
    }
    let mut counts: Vec<usize> = Vec::with_capacity(body.len());
    debug_assert_eq!(counts.capacity() * size_of::<usize>(), counts_bytes);
    let go = ret_lists(
        ix,
        st,
        c,
        fixed,
        meter,
        found,
        guard,
        &mut counts,
        counts_bytes,
    );
    // the lists' payload went with the inner call, and the sizes go before their charge
    drop(counts);
    guard.release_to(found.held_bytes());
    go
}

/// [`ret_found`]'s two passes over the lists, with `counts` the admitted buffer of their
/// sizes, which the caller drops and releases after it, whatever the answer.
#[allow(clippy::too_many_arguments)]
fn ret_lists<S: Sink>(
    ix: &Index,
    st: &State,
    c: &Clause,
    fixed: Option<(Lit, &Side)>,
    meter: &Meter,
    found: &mut Found,
    guard: &mut Guard<'_, S>,
    counts: &mut Vec<usize>,
    counts_bytes: usize,
) -> bool {
    use std::mem::size_of;
    let body = c.body();
    let is_fixed = |l: Lit| fixed.filter(|&(p, _)| p == l).map(|(_, prem)| prem);
    // the sizes of the lists, read through the meter
    let Some(mut bytes) = body.len().checked_mul(size_of::<Vec<Side>>()) else {
        guard.speculative_overflow();
        return false;
    };
    let mut most = 0usize;
    {
        let cf = cf_of(ix, &*guard);
        let out: &Guard<'_, S> = guard;
        let mut overflow = false;
        let mut read = |n: usize| meter.read(n, out);
        for &l in body {
            if !read(1) {
                return false;
            }
            let (n, b) = match is_fixed(l) {
                Some(prem) => (1, side_exact_bytes(prem.0.len(), prem.1.len())),
                None => {
                    let (mut n, mut b) = (0usize, Some(0usize));
                    if !ret_premises(st, l, cf, &mut read, &mut |s, h_len, _| {
                        n += 1;
                        b = b.and_then(|b| {
                            side_exact_bytes(s.body().len(), h_len).and_then(|x| b.checked_add(x))
                        });
                        true
                    }) {
                        return false;
                    }
                    (n, b)
                }
            };
            if n == 0 {
                return true;
            }
            let Some(b) = b.and_then(|b| {
                n.checked_mul(size_of::<Side>())
                    .and_then(|x| x.checked_add(b))
                    .and_then(|x| bytes.checked_add(x))
            }) else {
                overflow = true;
                break;
            };
            bytes = b;
            most = most.max(n);
            counts.push(n);
        }
        if overflow {
            guard.speculative_overflow();
            return false;
        }
    }
    let Some(prod_bytes) = side_exact_bytes(0, c.head().len()).and_then(|b| bytes.checked_add(b))
    else {
        guard.speculative_overflow();
        return false;
    };
    let scratch = if most < 2 {
        Some(0)
    } else {
        most.checked_mul(PRUNE_SCRATCH_ELEM)
    };
    let Some(scratch) = scratch else {
        guard.speculative_overflow();
        return false;
    };
    if !found.reserve_prod_admitted(prod_bytes, scratch, counts_bytes, guard) {
        return false;
    }
    // the lists, built in the capacity admitted for them
    let cf = cf_of(ix, &*guard);
    let out: &Guard<'_, S> = guard;
    let mut read = |n: usize| meter.read(n, out);
    let mut lists: Vec<Vec<Side>> = Vec::with_capacity(body.len());
    for (&l, &n) in body.iter().zip(counts.iter()) {
        if !read(1) {
            return false;
        }
        match is_fixed(l) {
            Some(prem) => {
                // the copy of the fixed premise reads each of its literals
                let Some(b) = copy_read(&prem.0, &mut read) else {
                    return false;
                };
                let Some(h) = copy_read(&prem.1, &mut read) else {
                    return false;
                };
                lists.push(vec![(b, h)]);
            }
            None => {
                let mut v = Vec::with_capacity(n);
                if !ret_premises(st, l, cf, &mut read, &mut |s, h_len, read| {
                    let Some(p) = side_read(s, l, h_len, read) else {
                        return false;
                    };
                    v.push(p);
                    true
                }) {
                    return false;
                }
                debug_assert_eq!(v.len(), n, "the store did not change between the reads");
                lists.push(v);
            }
        }
    }
    // the copy of the head reads each of its literals
    let Some(head) = copy_read(c.head(), &mut read) else {
        return false;
    };
    let base: Side = (Vec::new(), head);
    debug_assert_eq!(
        super::dl_rules::prod_inner_bytes(lists.capacity(), &lists, &base),
        prod_bytes
    );
    found.products_read(lists, base, &mut read)
}

/// What [`ret_premises`] gives each premise it keeps to: the premise, the number of its
/// head's literals other than the literal resolved on, and the read to copy it through.
type KeepPremise<'s, 'k> = dyn FnMut(&'s Clause, usize, &mut dyn FnMut(usize) -> bool) -> bool + 'k;

/// Visits M-return's premises on the body literal `l` of a returned clause: the context's
/// processed clauses other than markers where l is maximal, selected ones included, and with
/// `cf`, M-return-cf ([`MREPAIR_CF`]), only those whose body has no ground literal
/// ([`ground_body_with`]). It tells `read` of each index entry and of each literal it tests, and
/// gives `keep` each premise with the number of its head's literals other than l and the
/// same `read`, for a copy that reads each literal it copies ([`side_read`]). It is false
/// once read answers false or `keep` answers false.
fn ret_premises<'s>(
    st: &'s State,
    l: Lit,
    cf: Option<Cf>,
    read: &mut dyn FnMut(usize) -> bool,
    keep: &mut KeepPremise<'s, '_>,
) -> bool {
    let Some(d) = dl(st) else { return true };
    for &i in d.store.by_xl.get(&l).into_iter().flatten() {
        if !read(1) {
            return false;
        }
        let s = &d.store.clauses[i as usize];
        if d.store.is_dead(i as usize) {
            continue;
        }
        // the clause l → l, whose premise is l's own unit, and the head's literals other
        // than l, which size the premise's side
        let mut h_len = 0usize;
        for &m in s.c.head() {
            if !read(1) {
                return false;
            }
            #[cfg(test)]
            super::dl_rules::meter_probe::visit(1);
            h_len += usize::from(m != l);
        }
        if h_len == 0 && s.c.body() == [l] {
            continue;
        }
        if let Some(cf) = cf {
            match ground_body_with(cf, s.c.body(), read) {
                None => return false,
                Some(true) => continue,
                Some(false) => {}
            }
        }
        if !keep(&s.c, h_len, read) {
            return false;
        }
    }
    true
}

/// [`side`] of `c` without `l`, whose head holds `h_len` literals other than l, telling
/// `read` of each literal that the copy reads, `None` once read answers false.
fn side_read(
    c: &Clause,
    l: Lit,
    h_len: usize,
    read: &mut dyn FnMut(usize) -> bool,
) -> Option<Side> {
    let mut b = Vec::with_capacity(c.body().len());
    for &m in c.body() {
        if !read(1) {
            return None;
        }
        #[cfg(test)]
        super::dl_rules::meter_probe::visit(1);
        b.push(m);
    }
    let mut h = Vec::with_capacity(h_len);
    for &m in c.head() {
        if !read(1) {
            return None;
        }
        #[cfg(test)]
        super::dl_rules::meter_probe::visit(1);
        if m != l {
            h.push(m);
        }
    }
    debug_assert_eq!(h.len(), h_len);
    Some((b, h))
}

/// A copy of `src` with its exact length as capacity, telling `read` of each literal it
/// copies, `None` once read answers false.
fn copy_read(src: &[Lit], read: &mut dyn FnMut(usize) -> bool) -> Option<Vec<Lit>> {
    let mut v = Vec::with_capacity(src.len());
    for &m in src {
        if !read(1) {
            return None;
        }
        #[cfg(test)]
        super::dl_rules::meter_probe::visit(1);
        v.push(m);
    }
    Some(v)
}

/// The premises of M-return's resolution on each literal of `body`, for the diagnostic,
/// which tells `read` of what it reads ([`ret_premises`]) and is `None` once read answers
/// false.
fn ret_lists_with(
    st: &State,
    body: &[Lit],
    cf: Option<Cf>,
    read: &mut dyn FnMut(usize) -> bool,
) -> Option<Vec<Vec<Side>>> {
    let mut lists = Vec::with_capacity(body.len());
    for &l in body {
        let mut v = Vec::new();
        if !ret_premises(st, l, cf, read, &mut |s, h_len, read| {
            let Some(p) = side_read(s, l, h_len, read) else {
                return false;
            };
            v.push(p);
            true
        }) {
            return None;
        }
        lists.push(v);
    }
    Some(lists)
}

/// What M-return-cf's test of a premise's body reads: the index and the run's interned
/// literals.
type Cf<'a> = (&'a Index, &'a super::dl_clause::Lits);

/// M-return-cf's test, `Some` when the run's repair has [`MREPAIR_CF`].
fn cf_of<'a, S: Sink + ?Sized>(ix: &'a Index, out: &'a S) -> Option<Cf<'a>> {
    (out.dl().mrepair & MREPAIR_CF != 0).then(|| (ix, &out.dl().lits))
}

/// Whether a premise's body holds a ground literal, for M-return-cf: an interned literal
/// whose terms are constants or function terms of constants, so that it mentions neither x
/// nor y. It tells `read` of each literal it tests and is `None` once read answers false.
fn ground_body_with(
    (ix, lits): Cf,
    body: &[Lit],
    read: &mut dyn FnMut(usize) -> bool,
) -> Option<bool> {
    let inv = inv_of(ix, dix(ix));
    for &l in body {
        if !read(1) {
            return None;
        }
        #[cfg(test)]
        super::dl_rules::meter_probe::visit(1);
        if l.kind() == XL && super::dl_rules::no_xy(lits.view(l, inv)) {
            return Some(true);
        }
    }
    Some(false)
}

/// Row 1231's diagnostic, which `SPARKLES_ROOTED_MARKER_DIAG=1` turns on: after a rooted
/// run saturates, the run reports on stderr how often a context that is registered with the
/// root for a constant of a conditional ground trigger lies outside the successors of the
/// trigger's holder, so that the trigger's marker never reaches it.
pub(super) fn marker_diag() -> bool {
    #[cfg(test)]
    if let Some(on) = MARKER_DIAG_TEST.with(|c| c.get()) {
        return on;
    }
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        std::env::var_os("SPARKLES_ROOTED_MARKER_DIAG").is_some_and(|v| v == "1" || v == "2")
    })
}

#[cfg(test)]
thread_local! {
    static MARKER_DIAG_TEST: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

#[cfg(test)]
pub(super) fn with_marker_diag_override<R>(on: bool, f: impl FnOnce() -> R) -> R {
    struct Reset(Option<bool>);
    impl Drop for Reset {
        fn drop(&mut self) {
            MARKER_DIAG_TEST.with(|c| c.set(self.0));
        }
    }
    let prev = MARKER_DIAG_TEST.with(|c| c.replace(Some(on)));
    let _reset = Reset(prev);
    f()
}

/// Whether row 1231's diagnostic also prints each pair, which `SPARKLES_ROOTED_MARKER_DIAG=2`
/// turns on.
fn marker_detail() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("SPARKLES_ROOTED_MARKER_DIAG").is_some_and(|v| v == "2"))
}

/// The diagnostic tier used by differential tests of the old decline.
pub(super) fn marker_decline(on: bool) -> Option<usize> {
    on.then_some(4)
}

/// The tiers of [`marker_trips`].
pub(super) const MARKER_TIERS: usize = 5;

/// What one context of a rooted run holds for [`marker_trips`].
pub(super) struct MarkerCtx {
    pub(super) me: Ex,
    /// the context's successors
    pub(super) succ: Vec<Ex>,
    /// the context's maximal ground triggers that a processed clause other than a marker has
    pub(super) held: Vec<Lit>,
    /// in the root, the contexts registered for each constant
    pub(super) edges: Vec<(u32, Vec<Ex>)>,
    /// in the root, the heads of its live facts with one literal
    pub(super) units: Vec<Lit>,
}

/// What [`marker_deficits`] reads of one context, which [`marker_def`] copies only with the
/// diagnostic, beside the context's [`MarkerCtx`], so that a copy without it is no larger.
#[derive(Default)]
pub(super) struct MarkerDef {
    /// whether the context is unsatisfiable, which discharges what it is owed
    bottom: bool,
    /// in another context, the ground literals whose markers it holds or has a live clause
    /// that subsumes, in order
    marks: Vec<Lit>,
    /// in another context, the live root clauses with ground bodies that it holds every body
    /// literal of and lacks a product of, and those whose products are too many to check
    owed: usize,
    unchecked: usize,
}

/// The factor by which a vector's capacity or a hash table's buckets can pass the
/// entries they hold: a vector doubles, and a table keeps 7 of 8 buckets at most and
/// rounds them up to a power of two.
const SLACK: usize = 3;

/// The counts of the copies of the marker pass that [`marker_search_bytes`] sizes, which
/// the pass adds up as it makes each copy, so that sizing the search scans no list
/// (roadmap item 1260).
#[derive(Clone, Copy, Default)]
pub(super) struct MarkerSize {
    n: usize,
    succ: usize,
    root: usize,
}

impl MarkerSize {
    /// Counts the copy `c`.
    pub(super) fn add(&mut self, c: &MarkerCtx) {
        self.n = self.n.saturating_add(1);
        self.succ = self.succ.saturating_add(c.succ.len());
        self.root = self
            .root
            .saturating_add(c.units.len().saturating_add(c.edges.len()));
    }
}

/// A bound on the bytes of the maps, sets and buffers that [`marker_trips`] builds over
/// the copies that `size` counts with a `stop`, which the run admits before the search: the
/// index by context, the predecessors with their lists, the root's reach, its successors
/// and the singleton contexts, the root's units and registrations, one holder's successors
/// and predecessors at a time, and the copies of successor lists that the searches take.
pub(super) fn marker_search_bytes(size: MarkerSize) -> usize {
    use std::mem::size_of;
    let MarkerSize { n, succ, root } = size;
    // a hash entry of a context, of a context and its index, of a context and its list
    let set = size_of::<Ex>() + 1;
    let map = size_of::<(Ex, usize)>() + 1;
    let list = size_of::<(Ex, Vec<Ex>)>() + 1;
    let tables = n * (map + list + 4 * set) + root * (size_of::<(u32, &[Ex])>() + 1);
    // the predecessor lists and the copies of successor lists taken while searching
    let buffers = succ * size_of::<Ex>() * 2;
    SLACK * (tables + buffers)
}

/// What [`marker_trips`] needs of the context `me` with the state `st`.
/// `admit` takes the bytes the copy will hold, and with a negative count gives back
/// those of its scratch sets, before anything is allocated. A refusal ends the copy with
/// `Err`, and the run stops as past its memory budget. The copy checks `poll` as it starts
/// and charges it with the clauses, literals, registrations and units it reads, after every
/// [`METER_CHECK`](super::dl_rules::METER_CHECK) of them, as [`Reads`] does, and is `Err`
/// once poll answers false, so that the run's deadline and cancellation bound it (item
/// 1260).
pub(super) fn marker_ctx(
    ix: &Index,
    me: Ex,
    st: &State,
    lits: &super::dl_clause::Lits,
    admit: &mut dyn FnMut(isize) -> bool,
    poll: &mut dyn FnMut(usize) -> bool,
) -> Result<Option<MarkerCtx>, ()> {
    let mut rd = Reads::new(poll);
    if !rd.check(0) {
        return Err(());
    }
    let Some(x) = dl(st) else { return Ok(None) };
    let dx = dix(ix);
    let inv = inv_of(ix, dx);
    let is_root = dx.root == Some(me);
    // bounds on what the copy holds and on its scratch set of ground literals, with
    // the slack of a vector's or a table's capacity
    let ground = x.root.as_deref().map_or(0, |r| r.ground.len());
    let scratch = (SLACK * ground * (std::mem::size_of::<Lit>() + 1)) as isize;
    let mut kept = ground * std::mem::size_of::<Lit>()
        + (x.edges().len() + x.root.as_deref().map_or(0, |r| r.by_succ.len()) + st.subs.len())
            * std::mem::size_of::<Ex>();
    if is_root {
        kept += x.store.clauses.len() * std::mem::size_of::<Lit>();
        if let Some(r) = x.root.as_deref() {
            // the registrations' lengths read one constant at a time
            let mut regs = 0usize;
            for v in r.edges.values() {
                if !rd.read(1) {
                    return Err(());
                }
                #[cfg(test)]
                super::dl_rules::meter_probe::visit(1);
                regs = regs.saturating_add(v.len());
            }
            kept += r.edges.len() * std::mem::size_of::<(u32, Vec<Ex>)>()
                + regs * std::mem::size_of::<Ex>();
        }
    }
    let kept = SLACK * kept;
    if !admit(kept as isize + scratch) {
        return Err(());
    }
    let mut held = Vec::new();
    if let Some(r) = x.root.as_deref()
        && !r.ground.is_empty()
    {
        // every maximal literal of a processed clause other than a marker, dead or not,
        // since a clause can have several and Stored::max holds the first
        let mut own: FxHashSet<Lit> = FxHashSet::default();
        for i in 0..x.store.clauses.len() as u32 {
            // a read for the clause and one for each of its maximal literals
            if !rd.read(1) {
                return Err(());
            }
            if is_marker(&x.store.clauses[i as usize].c) {
                continue;
            }
            for m in x.store.maxes(i) {
                if !rd.read(1) {
                    return Err(());
                }
                if m.kind() == XL && r.ground_positions.contains_key(&m.xid()) {
                    own.insert(m);
                }
            }
        }
        for &xid in &r.ground {
            if !rd.read(1) {
                return Err(());
            }
            let l = Lit::xl(xid);
            if own.contains(&l) && ground_trigger(lits.view(l, inv)) {
                held.push(l);
            }
        }
    }
    let mut edges = Vec::new();
    let mut units = Vec::new();
    if is_root {
        if let Some(r) = x.root.as_deref() {
            edges.reserve_exact(r.edges.len());
            for (&u, v) in &r.edges {
                if !rd.read(1) {
                    return Err(());
                }
                #[cfg(test)]
                super::dl_rules::meter_probe::visit(1);
                // the registrations copied one by one, so that a long list meets the checks
                let mut w = Vec::with_capacity(v.len());
                for &e in v {
                    if !rd.read(1) {
                        return Err(());
                    }
                    #[cfg(test)]
                    super::dl_rules::meter_probe::visit(1);
                    w.push(e);
                }
                edges.push((u, w));
            }
        }
        for (clause_id, s) in x.store.clauses.iter().enumerate() {
            if !rd.read(1) {
                return Err(());
            }
            if !x.store.is_dead(clause_id) && s.c.body().is_empty() && s.c.head().len() == 1 {
                units.push(s.c.head()[0]);
            }
        }
    }
    admit(-scratch);
    let Some(succ) = successors_read(ix, st, &mut rd) else {
        return Err(());
    };
    if !rd.end() {
        return Err(());
    }
    Ok(Some(MarkerCtx {
        me,
        succ,
        held,
        edges,
        units,
    }))
}

/// Whether `e` is the root of the rooted run.
pub(super) fn is_root(ix: &Index, e: Ex) -> bool {
    dix(ix).root == Some(e)
}

/// The root's live clauses whose bodies are ground triggers, which [`marker_def`] reads, for
/// the diagnostic.
pub(super) fn marker_root_gbody(
    ix: &Index,
    me: Ex,
    st: &State,
    lits: &super::dl_clause::Lits,
    poll: &mut dyn FnMut(usize) -> bool,
) -> Option<Vec<Clause>> {
    let inv = inv_of(ix, dix(ix));
    let Some(x) = dl(st).filter(|_| is_root(ix, me)) else {
        return Some(Vec::new());
    };
    let mut rd = Reads::new(poll);
    let mut rg = Vec::new();
    for (clause_id, s) in x.store.clauses.iter().enumerate() {
        // a read for the clause and one for each literal of its body
        if !rd.read(1) {
            return None;
        }
        let mut triggers = !x.store.is_dead(clause_id) && !s.c.body().is_empty();
        for &l in s.c.body() {
            if !rd.read(1) {
                return None;
            }
            triggers = triggers && l.kind() == XL && ground_trigger(lits.view(l, inv));
        }
        if triggers {
            rg.push(s.c.clone());
        }
    }
    rd.end().then_some(rg)
}

/// The choices of one product of [`marker_def`] past which a pair counts as unchecked.
const DEF_CHOICES: usize = 1 << 16;

/// The deficits' copy of the context `m` with the state `st`, for the diagnostic and outside
/// the run's memory budget, as the diagnostic's sets are. `rg` holds the root's live clauses
/// with ground bodies ([`marker_root_gbody`]). A clause is owed to the context when the
/// context holds every body literal, is satisfiable, and lacks one of the products that
/// M-return derives from it, each choice of a live premise with each body literal maximal
/// merged with the clause's head: the product is neither a tautology, after the sorting and
/// the tests that `derive` applies first in a rooted run (owl:Thing and owl:Nothing over
/// constants, a head literal in the body, an equality beside its inequality), nor subsumed
/// by a live clause of the context. derive's other simplifications are not replayed, so a
/// product they drop can count. With `cf`, the run's M-return-cf ([`MREPAIR_CF`]), the
/// products take only the premises that M-return-cf takes, so the deficit checks the
/// delivery of the rule the run applies, not what M-return-cf leaves out. A product that
/// derive promoted to the root as a fact ([`super::dl_rules::DlSt`]'s promoted heads) is
/// held. The copy charges `poll` with its reads and choices, after every
/// [`METER_CHECK`](super::dl_rules::METER_CHECK) of them, and is `Err` once poll answers
/// false, so that the run's deadline and cancellation bound it.
pub(super) fn marker_def(
    ix: &Index,
    m: &MarkerCtx,
    st: &State,
    rg: &[Clause],
    lits: &super::dl_clause::Lits,
    cf: bool,
    poll: &mut dyn FnMut(usize) -> bool,
) -> Result<Option<MarkerDef>, ()> {
    let Some(x) = dl(st) else { return Ok(None) };
    let is_root = is_root(ix, m.me);
    let mut rd = Reads::new(poll);
    let mut marks = Vec::new();
    for &xid in x.root.as_deref().into_iter().flat_map(|r| &r.gmarks) {
        if !rd.read(1) {
            return Err(());
        }
        marks.push(Lit::xl(xid));
    }
    for (clause_id, s) in x.store.clauses.iter().enumerate() {
        if !rd.read(1) {
            return Err(());
        }
        if x.store.is_dead(clause_id) {
            continue;
        }
        let (b, h) = (s.c.body(), s.c.head());
        let one: Vec<Lit> = b.iter().chain(h).copied().collect();
        if one.len() <= 2
            && b.len() <= 1
            && h.len() <= 1
            && one.windows(2).all(|w| w[0] == w[1])
            && let Some(&l) = one.first()
            && l.kind() == XL
        {
            marks.push(l);
        }
    }
    marks.sort_unstable();
    marks.dedup();
    let (mut owed, mut unchecked) = (0, 0);
    if !is_root && !st.bottom && !rg.is_empty() {
        let mut held: FxHashSet<Lit> = FxHashSet::default();
        for &l in &m.held {
            if !rd.read(1) {
                return Err(());
            }
            held.insert(l);
        }
        for c in rg {
            // a read for the clause and one for each literal of its body
            if !rd.read(1) {
                return Err(());
            }
            let mut all = true;
            for l in c.body() {
                if !rd.read(1) {
                    return Err(());
                }
                all = all && held.contains(l);
            }
            if !all {
                continue;
            }
            // the premises, each candidate and each literal it tests read
            let lists = ret_lists_with(st, c.body(), cf.then_some((ix, lits)), &mut |n| rd.read(n))
                .ok_or(())?;
            let n = lists
                .iter()
                .try_fold(1usize, |n, l| n.checked_mul(l.len()))
                .unwrap_or(usize::MAX);
            if n > DEF_CHOICES {
                unchecked += 1;
                continue;
            }
            if n > 0 && !products_held(ix, st, &lists, c.head(), lits, &mut rd).ok_or(())? {
                owed += 1;
            }
        }
    }
    if !rd.end() {
        return Err(());
    }
    Ok(Some(MarkerDef {
        bottom: st.bottom,
        marks,
        owed,
        unchecked,
    }))
}

/// Whether [`marker_def`] takes M-return-cf's premises for the repair's mode `mode`: only
/// where M-return ran with [`MREPAIR_CF`], since without [`MREPAIR_ON`] no rule restricted
/// them.
pub(super) fn marker_def_cf(mode: u8) -> bool {
    mode & (MREPAIR_ON | MREPAIR_CF) == MREPAIR_ON | MREPAIR_CF
}

/// The diagnostic's count of what it reads, item 1280's [`Meter`] over a `poll`: it charges
/// poll a conclusion for each [`WORK_READS`] reads and checks the bounds through it after
/// every [`METER_CHECK`](super::dl_rules::METER_CHECK) reads, and stops once poll answers
/// false. The redundancy test of
/// each product in [`products_held`] reads through it too, and so do the copies of
/// [`marker_ctx`] and the count of [`marker_trips`] (roadmap item 1260).
struct Reads<'a> {
    meter: Meter,
    poll: &'a mut dyn FnMut(usize) -> bool,
}

impl<'a> Reads<'a> {
    fn new(poll: &'a mut dyn FnMut(usize) -> bool) -> Self {
        Reads {
            meter: Meter::new(Bill::Work),
            poll,
        }
    }

    /// Counts `k` reads, false when a check of the bounds stopped the diagnostic.
    fn read(&mut self, k: usize) -> bool {
        self.meter.read_poll(k, self.poll)
    }

    /// Charges `w` conclusions and checks the bounds at once.
    fn check(&mut self, w: usize) -> bool {
        (self.poll)(w)
    }

    /// Charges the reads since the last check and checks the bounds, false when the check
    /// stopped the diagnostic.
    fn end(self) -> bool {
        self.meter.end_poll(self.poll)
    }
}

/// Keeps the literals of `v` that `keep` keeps, in their order, reading each literal it
/// tests through `rd`, `None` once a check of the bounds stopped the diagnostic.
fn retain_read(v: &mut Vec<Lit>, rd: &mut Reads, keep: impl Fn(Lit) -> bool) -> Option<()> {
    let mut w = 0;
    for r in 0..v.len() {
        if !rd.read(1) {
            return None;
        }
        #[cfg(test)]
        super::dl_rules::meter_probe::visit(1);
        let l = v[r];
        if keep(l) {
            v[w] = l;
            w += 1;
        }
    }
    v.truncate(w);
    Some(())
}

/// Removes the repeats of the sorted `v`, reading each literal it compares through `rd`,
/// `None` once a check of the bounds stopped the diagnostic.
fn dedup_read(v: &mut Vec<Lit>, rd: &mut Reads) -> Option<()> {
    let mut w = 0;
    for r in 0..v.len() {
        if !rd.read(1) {
            return None;
        }
        #[cfg(test)]
        super::dl_rules::meter_probe::visit(1);
        if w == 0 || v[w - 1] != v[r] {
            v[w] = v[r];
            w += 1;
        }
    }
    v.truncate(w);
    Some(())
}

/// Whether the context holds every product of `lists` with the head `head`: each is a
/// tautology or a live clause of the context subsumes it.
fn products_held(
    ix: &Index,
    st: &State,
    lists: &[Vec<Side>],
    head: &[Lit],
    lits: &super::dl_clause::Lits,
    rd: &mut Reads,
) -> Option<bool> {
    use super::dl_clause::X;
    let Some(x) = dl(st) else { return Some(false) };
    let inv = inv_of(ix, dix(ix));
    let is =
        |l: Lit, a: Ex| l.kind() == XL && matches!(lits.view(l, inv), XLit::Atom(b, _) if b == a);
    let mut at = vec![0usize; lists.len()];
    loop {
        // a choice counts as a conclusion
        if !rd.read(WORK_READS) {
            return None;
        }
        // the copy of the base's head and of each chosen premise reads each of its literals
        let mut body: Vec<Lit> = Vec::new();
        let mut hd: Vec<Lit> = Vec::with_capacity(head.len());
        let copy = |v: &mut Vec<Lit>, src: &[Lit], rd: &mut Reads| -> Option<()> {
            for &m in src {
                if !rd.read(1) {
                    return None;
                }
                #[cfg(test)]
                super::dl_rules::meter_probe::visit(1);
                v.push(m);
            }
            Some(())
        };
        copy(&mut hd, head, rd)?;
        for (l, &i) in lists.iter().zip(&at) {
            copy(&mut body, &l[i].0, rd)?;
            copy(&mut hd, &l[i].1, rd)?;
        }
        // the normalization of the assembled clause reads each of its literals as it filters
        // them and as it removes repeats, and its test of a tautology reads each literal it
        // compares, the nested search for an equality's inequality included and each step
        // of the walk over the sorted body and head. The library sorts read without the
        // meter (roadmap item 1319).
        let true_x = |l: Lit| l.kind() == X && (l.atom() == TOP || st.subs.contains(&l.atom()));
        retain_read(&mut body, rd, |l| !true_x(l) && !is(l, TOP))?;
        retain_read(&mut hd, rd, |l| !is(l, BOTTOM))?;
        body.sort_unstable();
        dedup_read(&mut body, rd)?;
        hd.sort_unstable();
        dedup_read(&mut hd, rd)?;
        let mut taut = lits.complementary_with(&hd, inv, &mut |n| rd.read(n))?;
        // each head literal is a read, which covers its own tests and its comparison with
        // the body literal the walk stands on, and each step of the walk past a smaller body
        // literal is a read
        let mut j = 0;
        for &l in &hd {
            if taut {
                break;
            }
            if !rd.read(1) {
                return None;
            }
            #[cfg(test)]
            super::dl_rules::meter_probe::visit(1);
            if true_x(l) || is(l, TOP) {
                taut = true;
                break;
            }
            while j < body.len() && body[j] < l {
                if !rd.read(1) {
                    return None;
                }
                #[cfg(test)]
                super::dl_rules::meter_probe::visit(1);
                j += 1;
            }
            taut = body.get(j) == Some(&l);
        }
        // a fact that derive sent the root ([`super::dl_rules::derive`]) is held, which one
        // lookup of the whole head finds without the meter (roadmap item 1319)
        let promoted = body.is_empty() && x.promoted.contains(hd.as_slice());
        if !taut && !promoted {
            // the signature reads each literal of the clause, which the store's search
            // takes as the sorted body and head without a copy of them
            let mut sig = 0u64;
            for &l in body.iter().chain(&hd) {
                if !rd.read(1) {
                    return None;
                }
                #[cfg(test)]
                super::dl_rules::meter_probe::visit(1);
                sig |= l.sig_bit();
            }
            if !x
                .store
                .subsumed_with(&body, &hd, sig, &mut |n| rd.read(n))?
            {
                return Some(false);
            }
        }
        let mut k = lists.len();
        loop {
            if k == 0 {
                return Some(true);
            }
            k -= 1;
            at[k] += 1;
            if at[k] < lists[k].len() {
                break;
            }
            at[k] = 0;
        }
    }
}

/// Counts, for each tier, the conditional ground triggers, their constants and the pairs
/// of a trigger's holder and a context registered with the root for one of the trigger's
/// constants, that the holder's markers do not reach. A trigger is conditional when it is
/// no fact of the root. The tiers leave out more contexts in turn: tier 0 leaves out only
/// the holder and its successors, tier 1 also the holder's predecessors, tier 2 also the
/// constant's singleton context, tier 3 also the contexts that the root does not reach,
/// and tier 4 also the root's own successors. With `stop`, and without the pairs on
/// stderr, the count ends at the first pair of that tier, which is all a decline needs.
/// The answer also counts the pair set P_R of the repair (PLAN v3.1, D3), the pairs that
/// tier 0 keeps whose context the root reaches, as triples of holder, trigger and context
/// and as sends, the distinct pairs of context and trigger. Those two counts are complete
/// only without `stop`, and the run builds the sets of distinct triggers, constants and
/// sends only then, for the diagnostic, outside the run's memory budget. The count charges
/// `poll` with the contexts, successors, literals and registrations it reads and the
/// contexts and edges its searches visit, checks it after every
/// [`METER_CHECK`](super::dl_rules::METER_CHECK) of them and at its end, and is `None` once
/// poll answers false, so that the run's deadline and cancellation bound the pass that the
/// decline and the diagnostic run after a rooted run saturates (item 1260).
pub(super) fn marker_trips(
    ix: &Index,
    cs: &[MarkerCtx],
    lits: &super::dl_clause::Lits,
    stop: Option<usize>,
    poll: &mut dyn FnMut(usize) -> bool,
) -> Option<([[usize; 3]; MARKER_TIERS], [usize; 2])> {
    let dx = dix(ix);
    let inv = inv_of(ix, dx);
    let mut out = [[0usize; 3]; MARKER_TIERS];
    let mut pr = [0usize; 2];
    let mut sends: FxHashSet<(Ex, Lit)> = FxHashSet::default();
    let Some(root) = dx.root else {
        return Some((out, pr));
    };
    let mut rd = Reads::new(poll);
    let mut by: FxHashMap<Ex, usize> = FxHashMap::default();
    for (i, c) in cs.iter().enumerate() {
        if !rd.read(1) {
            return None;
        }
        by.insert(c.me, i);
    }
    let Some(&ri) = by.get(&root) else {
        return rd.end().then_some((out, pr));
    };
    let detail = marker_detail();
    let stop = stop.filter(|_| !detail);
    // each entry of the sets and lists below is read before it is visited, so that a long
    // list meets the checks of the bounds (item 1260)
    let mut units: FxHashSet<Lit> =
        FxHashSet::with_capacity_and_hasher(cs[ri].units.len(), Default::default());
    for &l in &cs[ri].units {
        if !rd.read(1) {
            return None;
        }
        #[cfg(test)]
        super::dl_rules::meter_probe::visit(1);
        units.insert(l);
    }
    let mut edges: FxHashMap<u32, &[Ex]> =
        FxHashMap::with_capacity_and_hasher(cs[ri].edges.len(), Default::default());
    for (u, v) in &cs[ri].edges {
        if !rd.read(1) {
            return None;
        }
        #[cfg(test)]
        super::dl_rules::meter_probe::visit(1);
        edges.insert(*u, &v[..]);
    }
    let mut preds: FxHashMap<Ex, Vec<Ex>> = FxHashMap::default();
    for c in cs {
        if !rd.read(1) {
            return None;
        }
        for &w in &c.succ {
            if !rd.read(1) {
                return None;
            }
            #[cfg(test)]
            super::dl_rules::meter_probe::visit(1);
            preds.entry(w).or_default().push(c.me);
        }
    }
    let succ_of = |e: Ex| by.get(&e).map_or(&[][..], |&i| &cs[i].succ[..]);
    let pred_of = |e: Ex| preds.get(&e).map_or(&[][..], |v| &v[..]);
    let from_root = marker_reach(root, &succ_of, &mut rd)?;
    let mut root_succ: FxHashSet<Ex> =
        FxHashSet::with_capacity_and_hasher(cs[ri].succ.len(), Default::default());
    for &w in &cs[ri].succ {
        if !rd.read(1) {
            return None;
        }
        #[cfg(test)]
        super::dl_rules::meter_probe::visit(1);
        root_succ.insert(w);
    }
    let mut singleton: FxHashMap<u32, Ex> =
        FxHashMap::with_capacity_and_hasher(dx.consts.len(), Default::default());
    for &(u, n) in &dx.consts {
        if !rd.read(1) {
            return None;
        }
        #[cfg(test)]
        super::dl_rules::meter_probe::visit(1);
        singleton.insert(u, n);
    }
    let mut trig: [FxHashSet<Lit>; MARKER_TIERS] = Default::default();
    let mut kons: [FxHashSet<u32>; MARKER_TIERS] = Default::default();
    for c in cs {
        if !rd.read(1) {
            return None;
        }
        if c.me == root || c.held.is_empty() {
            continue;
        }
        // the holder's successors and predecessors, found only when a pair needs them
        let mut down: Option<FxHashSet<Ex>> = None;
        let mut up: Option<FxHashSet<Ex>> = None;
        for &l in &c.held {
            if !rd.read(1) {
                return None;
            }
            if units.contains(&l) {
                continue;
            }
            let mut us = Vec::new();
            consts(lits.view(l, inv), &mut us);
            us.sort_unstable();
            us.dedup();
            let mut regs: Vec<(u32, Ex)> = Vec::new();
            for &u in &us {
                let ds = edges.get(&u).copied().unwrap_or(&[]);
                if !rd.read(1) {
                    return None;
                }
                for &d in ds {
                    if !rd.read(1) {
                        return None;
                    }
                    #[cfg(test)]
                    super::dl_rules::meter_probe::visit(1);
                    regs.push((u, d));
                }
            }
            regs.sort_unstable_by_key(|&(_, d)| d);
            // the repeats of a destination removed one registration at a time, the first kept
            let mut w = 0;
            for i in 0..regs.len() {
                if !rd.read(1) {
                    return None;
                }
                #[cfg(test)]
                super::dl_rules::meter_probe::visit(1);
                if w == 0 || regs[w - 1].1 != regs[i].1 {
                    regs[w] = regs[i];
                    w += 1;
                }
            }
            regs.truncate(w);
            for (_, d) in regs {
                if !rd.read(1 + us.len()) {
                    return None;
                }
                if d == root {
                    continue;
                }
                // the tiers that need no search first, so that a decline skips the
                // searches of the pairs it cannot use
                let single = !us.iter().any(|v| {
                    singleton.get(v) == Some(&d) || super::dl_rules::singleton_of(ix, d) == Some(*v)
                });
                let reached = from_root.contains(&d);
                let direct = !root_succ.contains(&d);
                if let Some(t) = stop
                    && ![single, reached, direct][..t.saturating_sub(1).min(3)]
                        .iter()
                        .all(|&k| k)
                {
                    continue;
                }
                if down.is_none() {
                    down = Some(marker_reach(c.me, &succ_of, &mut rd)?);
                }
                if down.as_ref().is_some_and(|s| s.contains(&d)) {
                    continue;
                }
                if reached && stop.is_none() {
                    pr[0] += 1;
                    sends.insert((d, l));
                }
                if up.is_none() {
                    up = Some(marker_reach(c.me, &pred_of, &mut rd)?);
                }
                let keep = [
                    true,
                    !up.as_ref().is_some_and(|s| s.contains(&d)),
                    single,
                    reached,
                    direct,
                ];
                if detail {
                    let t = keep.iter().take_while(|&&k| k).count();
                    eprintln!(
                        "MARKER-PAIR tier<={} holder={} lit={} ctx={d}",
                        t.saturating_sub(1),
                        c.me,
                        super::dl_rules::tr(ix, lits, &[l])
                    );
                }
                let mut tier = 0;
                while tier < MARKER_TIERS && keep[..=tier].iter().all(|&k| k) {
                    out[tier][2] += 1;
                    // the sets of the diagnostic, which a decline does not build
                    if stop.is_none() {
                        trig[tier].insert(l);
                        kons[tier].extend(us.iter().copied());
                    }
                    tier += 1;
                }
                if stop.is_some_and(|t| out[t][2] > 0) {
                    pr[1] = sends.len();
                    return rd.end().then_some((out, pr));
                }
            }
        }
    }
    for t in 0..MARKER_TIERS {
        out[t][0] = trig[t].len();
        out[t][1] = kons[t].len();
    }
    pr[1] = sends.len();
    rd.end().then_some((out, pr))
}

/// The contexts that [`marker_trips`] reaches from `from` by `next`, `from` among them,
/// reading each context it visits and each edge it follows through `rd`, `None` once a
/// check of the bounds stopped the count.
fn marker_reach<'a>(
    from: Ex,
    next: &dyn Fn(Ex) -> &'a [Ex],
    rd: &mut Reads,
) -> Option<FxHashSet<Ex>> {
    let mut seen: FxHashSet<Ex> = FxHashSet::default();
    let mut todo = vec![from];
    seen.insert(from);
    while let Some(e) = todo.pop() {
        if !rd.read(1) {
            return None;
        }
        #[cfg(test)]
        super::dl_rules::meter_probe::visit(1);
        for &w in next(e) {
            if !rd.read(1) {
                return None;
            }
            #[cfg(test)]
            super::dl_rules::meter_probe::visit(1);
            if seen.insert(w) {
                todo.push(w);
            }
        }
    }
    Some(seen)
}

/// The two deficits of the marker repair (PLAN v3.1, D4), found at quiescence from the
/// contexts' clauses and not from the sends: the triples of P_R, holder, trigger and context,
/// whose context holds neither the trigger's marker nor a clause that subsumes it, and the
/// pairs of a live root clause whose body is ground triggers and a context that holds every
/// body literal and lacks one of the clause's M-return products ([`marker_def`]), and the
/// pairs whose products are too many to check. `defs` holds marker_def's copy of each
/// context of `cs`, in its order. The count charges `poll` with the contexts, successors,
/// literals, registrations and destinations it reads, checks it for each context and
/// after every [`METER_CHECK`](super::dl_rules::METER_CHECK) reads, and is `None` once
/// poll answers false.
pub(super) fn marker_deficits(
    ix: &Index,
    cs: &[MarkerCtx],
    defs: &[Option<MarkerDef>],
    lits: &super::dl_clause::Lits,
    poll: &mut dyn FnMut(usize) -> bool,
) -> Option<[usize; 3]> {
    let dx = dix(ix);
    let inv = inv_of(ix, dx);
    let mut out = [0usize; 3];
    let Some(root) = dx.root else {
        return Some(out);
    };
    let mut rd = Reads::new(poll);
    let mut by: FxHashMap<Ex, usize> = FxHashMap::default();
    for (i, c) in cs.iter().enumerate() {
        if !rd.read(1) {
            return None;
        }
        by.insert(c.me, i);
    }
    let Some(&ri) = by.get(&root) else {
        return rd.end().then_some(out);
    };
    let mut units: FxHashSet<Lit> = FxHashSet::default();
    for &l in &cs[ri].units {
        if !rd.read(1) {
            return None;
        }
        units.insert(l);
    }
    let mut edges: FxHashMap<u32, &[Ex]> = FxHashMap::default();
    for (u, v) in &cs[ri].edges {
        if !rd.read(1) {
            return None;
        }
        edges.insert(*u, &v[..]);
    }
    // the contexts that `from` reaches, each successor read a read
    let reach = |from: Ex, rd: &mut Reads| {
        let mut seen: FxHashSet<Ex> = FxHashSet::default();
        let mut todo = vec![from];
        seen.insert(from);
        while let Some(e) = todo.pop() {
            let succ = by.get(&e).map_or(&[][..], |&i| &cs[i].succ[..]);
            if !rd.read(1) {
                return None;
            }
            for &w in succ {
                if !rd.read(1) {
                    return None;
                }
                if seen.insert(w) {
                    todo.push(w);
                }
            }
        }
        Some(seen)
    };
    let from_root = reach(root, &mut rd)?;
    for c in cs {
        if !rd.check(1) {
            return None;
        }
        if c.me == root || c.held.is_empty() {
            continue;
        }
        let down = reach(c.me, &mut rd)?;
        let mut us = Vec::new();
        let mut to: Vec<Ex> = Vec::new();
        for &l in &c.held {
            if !rd.read(1) {
                return None;
            }
            if units.contains(&l) {
                continue;
            }
            us.clear();
            consts(lits.view(l, inv), &mut us);
            to.clear();
            for &d in us
                .iter()
                .flat_map(|u| edges.get(u).copied().unwrap_or(&[]).iter())
            {
                if !rd.read(1) {
                    return None;
                }
                if d != root && from_root.contains(&d) && !down.contains(&d) {
                    to.push(d);
                }
            }
            to.sort_unstable();
            to.dedup();
            for &d in &to {
                if !rd.read(1) {
                    return None;
                }
                let Some(&i) = by.get(&d) else { continue };
                let Some(dd) = defs.get(i).and_then(Option::as_ref) else {
                    continue;
                };
                if !dd.bottom && dd.marks.binary_search(&l).is_err() {
                    out[0] += 1;
                }
            }
        }
    }
    for d in defs.iter().flatten() {
        if !rd.read(1) {
            return None;
        }
        out[1] += d.owed;
        out[2] += d.unchecked;
    }
    rd.end().then_some(out)
}

#[cfg(test)]
pub(super) mod tests {
    use super::super::dl_norm::DlAx;
    use super::super::dl_rules::{DlRun, METER_CHECK};
    use super::super::index::{Axioms, Interner, RoleName};
    use super::super::saturate::{Bounds, Contexts, saturate};
    use super::*;
    use crate::model::{Class, NamedIndividual, ObjectProperty};
    use std::sync::OnceLock;

    /// A sink for M-return's late replay: its answer to every check of the run's bounds, the
    /// checks it was asked, and the bytes it holds reserved and their most.
    struct Bounded<'a> {
        run: &'a DlRun,
        go: bool,
        polls: std::cell::Cell<usize>,
        reads: std::cell::Cell<usize>,
        held: usize,
        peak: usize,
    }

    impl Sink for Bounded<'_> {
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
        fn reserve_data(&mut self, bytes: usize) -> bool {
            self.polls.set(self.polls.get() + 1);
            self.held += bytes;
            self.peak = self.peak.max(self.held);
            if !self.go {
                self.held -= bytes;
            }
            self.go
        }
        fn release_data(&mut self, bytes: usize) {
            self.held -= bytes;
        }
    }

    /// What a late replay did, [`late_replay`]'s answer.
    #[derive(Debug)]
    struct Late {
        /// the checks of the bounds before the caller drained the rule's other conclusions
        polls: usize,
        /// whether the store was interrupted then
        interrupted: bool,
        /// Distinct resolvents published by this fixture.
        conclusions: usize,
        /// Billed work, including insertion scans.
        work: usize,
        /// the most bytes reserved at once, and the bytes still reserved at the end
        peak: usize,
        held: usize,
    }

    /// A context other than the root holds `rets` returned clauses A(u) ∧ M(u) → H_n(u) and
    /// `partners` processed premises B_j(x) → M(u), with ground-free bodies so that
    /// M-return-cf keeps them, and takes the late premise K(x) → A(u) with the repair in
    /// `mode`, under a sink whose checks of the bounds all answer `go`.
    fn late_replay(mode: u8, rets: usize, partners: usize, go: bool) -> Late {
        let mut sig = Sig::new();
        let [a, m, k] = ["A", "M", "K"].map(|n| sig.class(n));
        let u = sig.ind("u");
        let bs: Vec<Ex> = (0..partners).map(|j| sig.class(&format!("B{j}"))).collect();
        let hs: Vec<Ex> = (0..rets).map(|n| sig.class(&format!("H{n}"))).collect();
        let (ix, _) = probe_ix(sig);
        let mut run = DlRun::new(false, Default::default());
        run.mrepair = mode;
        let inv = inv_of(&ix, dix(&ix));
        let lit = |a: Ex| match run.lits.lit(XLit::Atom(a, c(u, &ix)), inv) {
            Made::Lit(l) => l,
            _ => panic!("a literal"),
        };
        let (la, lm) = (lit(a), lit(m));
        let ids: Vec<u32> = hs
            .iter()
            .map(|&h| run.table.push(Clause::new(vec![la, lm], vec![lit(h)])))
            .collect();
        let mut st = State {
            init: true,
            ..State::default()
        };
        for &b in &bs {
            ds(&mut st)
                .store
                .add(Clause::new(vec![Lit::x(b)], vec![lm]));
        }
        let order = Rooted {
            ix: &ix,
            lits: &run.lits,
            inv: &inv,
            ground_total: true,
            total_named: false,
        };
        let mut max = Vec::new();
        while ds(&mut st)
            .store
            .next(&ix, Some(&order), &mut max)
            .is_some()
        {}
        let mut out = Bounded {
            run: &run,
            go,
            polls: std::cell::Cell::new(0),
            reads: Default::default(),
            held: 0,
            peak: 0,
        };
        let (_, mut m) = mtest(&mut st, &out);
        m.mheld.insert(la);
        m.rets.insert(la, ids);
        drop(m);
        let stored = ds(&mut st).store.clauses.len();
        let work = run.work();
        let premise = Clause::new(vec![Lit::x(k)], vec![la]);
        let prem = side(&premise, la);
        let mut found_guard = Guard::new(&mut out);
        let mut found = Found::default();
        on_max(
            &ix,
            k,
            &mut st,
            &premise,
            la,
            &prem,
            &mut found,
            &mut found_guard,
            true,
        );
        let interrupted = ds(&mut st).store.interrupted;
        drain_admitted(&ix, &mut st, found, &mut found_guard);
        drop(found_guard);
        let polls = out.polls.get();
        Late {
            polls,
            interrupted,
            work: run.work() - work,
            conclusions: ds(&mut st).store.clauses.len() - stored,
            peak: out.peak,
            held: out.held,
        }
    }

    #[test]
    fn m_return_s_late_replay_is_bounded_and_complete() {
        // the replay of many saved returns checks the run's bounds and admits what it
        // prepares batch by batch, so a refusal stops it before the returns are all
        // expanded, whatever their number, and with every check passed it derives each
        // return's resolvent with each partner, a last part batch included
        for mode in [MREPAIR_ON, MREPAIR_ON | MREPAIR_CF] {
            let (rets, partners) = (4 * M_POLL + 5, 3);
            let all = late_replay(mode, rets, partners, true);
            assert_eq!(all.conclusions, rets * partners, "mode {mode}: {all:?}");
            assert!(
                !all.interrupted && all.peak > 0 && all.held == 0,
                "mode {mode}: {all:?}"
            );
            let more = late_replay(mode, 4 * rets, partners, true);
            assert_eq!(
                more.conclusions,
                4 * rets * partners,
                "mode {mode}: {more:?}"
            );
            assert_eq!(more.peak, all.peak, "mode {mode}: one batch at a time");
            for rets in [rets, 4 * rets] {
                let cut = late_replay(mode, rets, partners, false);
                assert!(cut.polls >= 1 && cut.interrupted, "mode {mode}: {cut:?}");
                assert!(cut.work < M_POLL * partners, "mode {mode}: {cut:?}");
                assert!(
                    cut.peak <= all.peak && cut.held == 0,
                    "mode {mode}: {cut:?}"
                );
            }
        }
    }

    #[test]
    fn m_return_s_late_replay_closes_a_batch_on_its_bytes() {
        // with many partners a batch closes on RECORD_SLACK after a few returns, well before
        // M_POLL of them, so what the replay and its drain hold at once stays near the slack,
        // far below the returns' products together, whatever the number of returns
        for mode in [MREPAIR_ON, MREPAIR_ON | MREPAIR_CF] {
            let partners = 100;
            let one = late_replay(mode, 1, partners, true).peak;
            assert!(
                one > 0 && one < RECORD_SLACK / 2,
                "mode {mode}: one return {one}"
            );
            let rets = M_POLL - 1;
            let all = late_replay(mode, rets, partners, true);
            assert_eq!(all.conclusions, rets * partners, "mode {mode}: {all:?}");
            assert!(
                all.peak <= 2 * RECORD_SLACK,
                "mode {mode}: {all:?}, one {one}"
            );
            assert!(2 * all.peak < rets * one, "mode {mode}: {all:?}, one {one}");
            let more = late_replay(mode, 4 * rets, partners, true);
            assert_eq!(
                more.conclusions,
                4 * rets * partners,
                "mode {mode}: {more:?}"
            );
            assert!(
                more.peak <= 2 * RECORD_SLACK,
                "mode {mode}: {more:?}, {all:?}"
            );
            let cut = late_replay(mode, 4 * rets, partners, false);
            assert!(
                cut.polls >= 1 && cut.interrupted && cut.held == 0,
                "mode {mode}: {cut:?}"
            );
            assert!(cut.peak <= 2 * RECORD_SLACK, "mode {mode}: {cut:?}");
        }
    }

    /// The repair's modes that the bounds tests run: M-return alone and with M-return-cf.
    const MODES: [u8; 2] = [MREPAIR_ON, MREPAIR_ON | MREPAIR_CF];

    /// A sink for the repair's bounds: it records what the rules send, counts the checks
    /// of the run's bounds, answers each with `refuse` unset or among the first `after`,
    /// and stays stopped after a refusal or once `stop` is set, as a run does. It tracks
    /// the bytes reserved. With `grant`, a reservation checks only the budget, as the
    /// production sink grants memory without the full check of the bounds, and with
    /// `cadence` the sink keeps the activation's count of the meters' reads.
    struct Stops<'a> {
        run: &'a DlRun,
        polls: std::cell::Cell<usize>,
        stop: std::cell::Cell<bool>,
        refuse: bool,
        after: usize,
        budget: Option<usize>,
        overflow: bool,
        sent: Vec<(Ex, Concl)>,
        asked: usize,
        held: usize,
        peak: usize,
        grant: bool,
        cadence: Option<std::cell::Cell<usize>>,
    }

    impl<'a> Stops<'a> {
        fn new(run: &'a DlRun) -> Self {
            Stops {
                run,
                polls: Default::default(),
                stop: Default::default(),
                refuse: false,
                after: 0,
                budget: None,
                overflow: false,
                sent: Vec::new(),
                asked: 0,
                held: 0,
                peak: 0,
                grant: false,
                cadence: None,
            }
        }
    }

    impl Sink for Stops<'_> {
        fn meter_reads(&self) -> Option<&std::cell::Cell<usize>> {
            self.cadence.as_ref()
        }
        fn send(&mut self, e: Ex, c: Concl) {
            self.sent.push((e, c));
        }
        fn me(&mut self, _: Concl) {}
        fn dl(&self) -> &DlRun {
            self.run
        }
        fn go_on(&self) -> bool {
            self.polls.set(self.polls.get() + 1);
            if self.refuse && self.polls.get() > self.after {
                self.stop.set(true);
            }
            !self.stop.get()
        }
        fn stopped(&self) -> bool {
            self.stop.get()
        }
        fn speculative_overflow(&mut self) {
            self.overflow = true;
            self.stop.set(true);
        }
        fn retained_overflow(&mut self) {
            self.overflow = true;
            self.stop.set(true);
        }
        fn reserve_data(&mut self, n: usize) -> bool {
            self.asked += n;
            self.held += n;
            self.peak = self.peak.max(self.held);
            if self.budget.is_some_and(|b| self.held > b) {
                self.stop.set(true);
            }
            let ok = if self.grant {
                !self.stop.get()
            } else {
                self.go_on()
            };
            if !ok {
                self.held -= n;
            }
            ok
        }
        fn release_data(&mut self, n: usize) {
            self.held -= n;
        }
    }

    /// The literal `a(u)` of the run.
    fn glit(run: &DlRun, ix: &Index, a: Ex, u: Ex) -> Lit {
        match run.lits.lit(XLit::Atom(a, c(u, ix)), inv_of(ix, dix(ix))) {
            Made::Lit(l) => l,
            _ => panic!("a literal"),
        }
    }

    #[test]
    fn ground_send_prefix_preserves_early_repair_and_successor_order() {
        let mut sig = Sig::new();
        let [a, b, d] = ["A", "B", "D"].map(|name| sig.class(name));
        let u = sig.ind("u");
        let (ix, _) = probe_ix(sig);
        let run = DlRun::new(false, Default::default());
        let [a, b, d] = [a, b, d].map(|class| glit(&run, &ix, class, u));
        let mut st = State::default();
        let mut out = Stops::new(&run);
        let (first, second) = (500, Ex::MAX);

        ground_out(&ix, &mut st, a, &mut out);
        assert!(m_fwd(rst(&mut st, &out), first, b, &mut out));
        ground_out(&ix, &mut st, b, &mut out);
        ground_out(&ix, &mut st, d, &mut out);
        assert!(m_fwd(rst(&mut st, &out), first, d, &mut out));
        new_succ(&mut st, first, &mut out);
        new_succ(&mut st, second, &mut out);
        assert!(m_fwd(rst(&mut st, &out), first, d, &mut out));
        new_succ(&mut st, first, &mut out);
        ground_out(&ix, &mut st, a, &mut out);

        let r = rst(&mut st, &out);
        assert_eq!(r.next_ground_send(first), 3);
        assert_eq!(r.next_ground_send(second), 3);
        assert_eq!(r.ground_sent_early.len(), 2);
        assert_eq!(
            out.sent,
            [
                (first, b),
                (first, d),
                (first, a),
                (second, a),
                (second, b),
                (second, d)
            ]
            .map(|(to, l)| (to, Concl::HypL(l.xid())))
        );
        let mut copied = st.clone();
        out.sent.clear();
        new_succ(&mut copied, second, &mut out);
        assert!(out.sent.is_empty());
    }

    #[test]
    fn ground_send_growth_is_admitted_before_replay() {
        struct Ledger {
            remaining: usize,
            asked: usize,
            kept: usize,
        }

        impl Sink for Ledger {
            fn send(&mut self, _: Ex, _: Concl) {}
            fn me(&mut self, _: Concl) {}
            fn admit_dl(&mut self, bytes: usize) -> bool {
                self.asked = bytes;
                bytes <= self.remaining
            }
            fn commit_dl(&mut self, admitted: usize, kept: usize) {
                assert!(kept <= admitted);
                self.kept += kept;
            }
        }

        for position in [Some(0), Some(1), None] {
            let mut r = RootSt::default();
            let mut out = Ledger {
                remaining: usize::MAX,
                asked: 0,
                kept: 0,
            };
            let before = r.bytes();
            assert_eq!(
                r.record_ground_send(0, u32::MAX, position, &mut out),
                Some(true)
            );
            let cap = r.ground_sent_through.capacity() + r.ground_sent_early.capacity();
            for to in 1..cap as Ex {
                assert_eq!(
                    r.record_ground_send(to, u32::MAX, position, &mut out),
                    Some(true)
                );
            }
            assert_eq!(out.kept, r.bytes() - before);
            let entry = std::mem::size_of::<(Ex, u32)>();
            let growth = super::super::dl_clause::next_hash_table_bytes(cap, entry).unwrap();
            let before = r.bytes();
            out.remaining = growth - 1;
            assert_eq!(
                r.record_ground_send(100, u32::MAX, position, &mut out),
                None
            );
            assert_eq!(out.asked, growth);
            assert_eq!(r.bytes(), before);
            out.remaining = growth;
            let kept = out.kept;
            assert_eq!(
                r.record_ground_send(100, u32::MAX, position, &mut out),
                Some(true)
            );
            assert_eq!(out.kept - kept, growth - hash_table_bytes(cap, entry));
            assert_eq!(out.kept - kept, r.bytes() - before);
            assert_eq!(
                r.record_ground_send(100, u32::MAX, position, &mut out),
                Some(false)
            );
        }
    }

    #[test]
    fn the_repair_s_handlers_do_nothing_once_the_run_stopped() {
        // a run that stopped takes no further notice, reach or return: the handlers neither
        // record, allocate, charge nor send, and M-send's replay is cut off at its entry
        for mode in MODES {
            let mut sig = Sig::new();
            let [a, b, k] = ["A", "B", "K"].map(|n| sig.class(n));
            let u = sig.ind("u");
            let (ix, root) = probe_ix(sig);
            let mut run = DlRun::new(false, Default::default());
            run.mrepair = mode;
            let (ga, gb) = (glit(&run, &ix, a, u), glit(&run, &ix, b, u));
            let RTerm::C(cu) = c(u, &ix) else { panic!() };
            let mut st = State::default();
            let mut out = Stops::new(&run);
            let (r, mut m) = mtest(&mut st, &out);
            r.edges.insert(cu, vec![500]);
            m.reach_set.insert(500);
            m.holders.insert(ga, vec![501]);
            m.hold_set.insert((501, ga));
            m.held_at.insert(cu, vec![ga.xid()]);
            drop(m);
            let cid = run.table.push(Clause::new(vec![ga], vec![gb]));
            out.stop.set(true);
            let (work, bytes) = (run.work(), run.bytes());
            assert!(!rmark(&ix, &mut st, k, gb.xid(), &mut out), "mode {mode}");
            assert!(!rreach(&ix, root, &mut st, 600, &mut out), "mode {mode}");
            m_offer(&ix, &mut st, 0, &Clause::new(vec![ga], vec![gb]), &mut out);
            let m = mrep_get(dl(&st).unwrap(), &out);
            m_registered(ds(&mut st), m.as_deref(), 500, &[cu], &mut out);
            let m = m.unwrap();
            assert!(!m.hold_set.contains(&(k, gb)), "mode {mode}");
            assert!(
                m.gbody.is_empty() && !m.reach_set.contains(&600),
                "mode {mode}"
            );
            assert!(dl(&st).unwrap().store.interrupted, "mode {mode}");
            // a context other than the root that the stop finds without state keeps none
            let mut other = State::default();
            assert!(!rreach(&ix, k, &mut other, TOP, &mut out), "mode {mode}");
            assert!(!rret(&ix, &mut other, cid, &mut out), "mode {mode}");
            assert!(other.extra.is_none(), "mode {mode}");
            // M-send's notice and its late replay
            let mut other = State::default();
            ds(&mut other);
            let premise = Clause::new(vec![Lit::x(k)], vec![ga]);
            let prem = side(&premise, ga);
            assert!(
                !m_note(&ix, root, k, &mut other, ga, &prem, &mut out),
                "mode {mode}"
            );
            assert!(dl(&other).unwrap().root.is_none(), "mode {mode}");
            assert!(!m_poll(0, &mut other, &mut out), "mode {mode}");
            assert!(out.sent.is_empty(), "mode {mode}: {:?}", out.sent);
            assert_eq!((run.work(), run.bytes()), (work, bytes), "mode {mode}");
        }
    }

    /// A context that holds four premises with `A(u)` in their heads and four with `B(u)`,
    /// each with a body `K(x)` of its own, and the run's returned clause `A(u) ∧ B(u) → H(u)`,
    /// whose M-return is a product of two lists of four.
    fn wide_return(mode: u8) -> (Index, DlRun, State, u32) {
        let mut sig = Sig::new();
        let [a, b, h] = ["A", "B", "H"].map(|n| sig.class(n));
        let ks: Vec<Ex> = (0..8).map(|i| sig.class(&format!("K{i}"))).collect();
        let u = sig.ind("u");
        let (ix, _) = probe_ix(sig);
        let mut run = DlRun::new(false, Default::default());
        run.mrepair = mode;
        let (ga, gb, gh) = (
            glit(&run, &ix, a, u),
            glit(&run, &ix, b, u),
            glit(&run, &ix, h, u),
        );
        let mut st = State::default();
        for (i, &k) in ks.iter().enumerate() {
            let l = if i < 4 { ga } else { gb };
            let id = ds(&mut st).store.clauses.len() as u32;
            assert!(
                ds(&mut st)
                    .store
                    .add(Clause::new(vec![Lit::x(k)], vec![l]))
                    .is_some()
            );
            ds(&mut st).store.by_xl.entry(l).or_default().push(id);
        }
        let cid = run.table.push(Clause::new(vec![ga, gb], vec![gh]));
        (ix, run, st, cid)
    }

    #[test]
    fn m_return_reserves_its_fold_tables() {
        for mode in MODES {
            // granted: the reservation covers the product's tables and is released after
            let (ix, run, mut st, cid) = wide_return(mode);
            let stored = dl(&st).unwrap().store.clauses.len();
            let mut out = Stops::new(&run);
            assert!(rret(&ix, &mut st, cid, &mut out), "mode {mode}");
            let derived = dl(&st).unwrap().store.clauses.len() - stored;
            assert!(derived > 0, "mode {mode}: the return derives");
            assert!(!dl(&st).unwrap().store.interrupted, "mode {mode}");
            assert_eq!(out.held, 0, "mode {mode}: everything reserved is released");
            // 16 unions in a table of 32 buckets, which grew from 16, beyond 48 bytes each
            assert!(out.peak >= 32 * 49 - 16 * 48, "mode {mode}: {}", out.peak);
        }
    }

    #[test]
    fn a_refused_m_return_reservation_stops_the_return() {
        // refused at its first check: nothing is derived and the store is interrupted
        for mode in MODES {
            let (ix, run, mut st, cid) = wide_return(mode);
            let stored = dl(&st).unwrap().store.clauses.len();
            let mut out = Stops::new(&run);
            out.refuse = true;
            assert!(rret(&ix, &mut st, cid, &mut out), "mode {mode}");
            assert_eq!(
                dl(&st).unwrap().store.clauses.len(),
                stored,
                "mode {mode}: nothing derived after the refusal"
            );
            assert!(dl(&st).unwrap().store.interrupted, "mode {mode}");
            assert!(out.stop.get() && out.asked > 0, "mode {mode}");
            assert_eq!(
                out.held, 0,
                "mode {mode}: the refused reservation is released"
            );
        }
    }

    /// A context holding `counts[i]` distinct non-ground singleton premises for body
    /// literal `i` of a returned clause `A0(u) ∧ ... ∧ A_{n-1}(u) → H(u)`.
    pub(in crate::classify) fn multi_list_return(
        mode: u8,
        counts: &[usize],
    ) -> (Index, DlRun, State, u32, Vec<Lit>, Lit) {
        let mut sig = Sig::new();
        let h = sig.class("H");
        let atoms: Vec<Ex> = (0..counts.len())
            .map(|i| sig.class(&format!("A{i}")))
            .collect();
        let total: usize = counts.iter().sum();
        let ks: Vec<Ex> = (0..total).map(|i| sig.class(&format!("K{i}"))).collect();
        let u = sig.ind("u");
        let (ix, _) = probe_ix(sig);
        let mut run = DlRun::new(false, Default::default());
        run.mrepair = mode;
        let lits: Vec<Lit> = atoms.iter().map(|&a| glit(&run, &ix, a, u)).collect();
        let gh = glit(&run, &ix, h, u);
        let mut st = State::default();
        let mut ki = 0usize;
        for (&l, &cnt) in lits.iter().zip(counts) {
            for _ in 0..cnt {
                let k = ks[ki];
                ki += 1;
                let id = ds(&mut st).store.clauses.len() as u32;
                assert!(
                    ds(&mut st)
                        .store
                        .add(Clause::new(vec![Lit::x(k)], vec![l]))
                        .is_some()
                );
                ds(&mut st).store.by_xl.entry(l).or_default().push(id);
            }
        }
        let cid = run.table.push(Clause::new(lits.clone(), vec![gh]));
        (ix, run, st, cid, lits, gh)
    }

    #[test]
    fn a_return_charges_what_its_product_holds() {
        // A unit H(u) subsumes every conclusion of the return, so the run stores nothing and
        // what the heap holds past the start is what the return builds, its premise lists
        // and its product's tables. The charge covers the heap and stays within a small
        // factor of it, where the bound that item 1280 removed took one union per choice.
        for mode in MODES {
            let (ix, run, mut st, cid, _, gh) = multi_list_return(mode, &[64, 64]);
            assert!(
                ds(&mut st)
                    .store
                    .add(Clause::new(vec![], vec![gh]))
                    .is_some()
            );
            let stored = dl(&st).unwrap().store.clauses.len();
            let before = st.bytes() + run.mtab_bytes();
            let copy = run.table.get(cid).bytes();
            let mut out = Stops::new(&run);
            let (go, heap) =
                super::super::numeric::tests::measure(|| rret(&ix, &mut st, cid, &mut out));
            // the sink counts no retained growth (`admit_dl`), so the return's record of the
            // clause under its body literals is added from the state's own count and the
            // repair's table (item 1247), with the copy of the clause that the return holds
            // while it runs
            let retained = st.bytes() + run.mtab_bytes() - before;
            assert!(go, "mode {mode}");
            assert_eq!(
                dl(&st).unwrap().store.clauses.len(),
                stored,
                "mode {mode}: every conclusion is subsumed"
            );
            assert!(!dl(&st).unwrap().store.interrupted, "mode {mode}");
            assert_eq!(out.held, 0, "mode {mode}");
            assert!(
                out.peak + retained + copy >= heap.peak,
                "mode {mode}: charged {} with {retained} retained and a copy of {copy} below \
                 the heap's {}",
                out.peak,
                heap.peak
            );
            assert!(
                out.peak <= 4 * heap.peak,
                "mode {mode}: charged {} against the heap's {}",
                out.peak,
                heap.peak
            );
        }
    }

    #[test]
    fn a_wide_m_return_stops_on_its_tables_before_it_derives() {
        // Six lists of 512 premises followed by 8 give 2^57 choices from only 3,080
        // distinct premises. Since item 1280 the return reserves no bound on the product's
        // tables before it drains, which here would pass any budget, and the product's
        // steps charge their tables as they grow, so the budget stops the return within
        // its second step, before its last step derives anything, without an overflow.
        for mode in MODES {
            let (ix, run, mut st, cid, _, _) =
                multi_list_return(mode, &[512, 512, 512, 512, 512, 512, 8]);
            let stored = dl(&st).unwrap().store.clauses.len();
            let mut out = Stops::new(&run);
            out.budget = Some(4 << 20);
            assert!(rret(&ix, &mut st, cid, &mut out), "mode {mode}");
            assert!(!out.overflow, "mode {mode}: a representable charge");
            assert!(out.stop.get(), "mode {mode}: the budget stops the return");
            // the refused request is the last one, so what was asked stays near the budget
            assert!(out.peak < 16 << 20, "mode {mode}: {}", out.peak);
            assert_eq!(out.held, 0, "mode {mode}");
            assert!(dl(&st).unwrap().store.interrupted, "mode {mode}");
            assert_eq!(
                dl(&st).unwrap().store.clauses.len(),
                stored,
                "mode {mode}: nothing derived"
            );
        }
    }

    /// Item 1280's harness: one run of a metered step on a fixture of size `n`, which
    /// answers the reads it must make at least and the checks of the bounds that its sink
    /// counted. The harness grows `n` eight times over and asserts that the meters never
    /// count more than `most` reads between two checks, that the metered steps never make
    /// more than `METER_CHECK` reads between two checks, as they count them where they make
    /// them ([`super::super::dl_rules::meter_probe::visit`]), that every read the fixture
    /// needs was counted, and that the sink saw a check for every `METER_CHECK` reads.
    fn meter_grows(
        what: &str,
        most: usize,
        sizes: [usize; 4],
        run: impl Fn(usize) -> (usize, usize),
    ) {
        let mut last = 0;
        for n in sizes {
            let _ = super::super::dl_rules::meter_probe::take();
            let _ = super::super::dl_rules::meter_probe::take_gap();
            let (need, polls) = run(n);
            let (reads, checks, between) = super::super::dl_rules::meter_probe::take();
            let made = super::super::dl_rules::meter_probe::take_gap();
            assert!(
                between <= most,
                "{what} at {n}: {between} reads between two checks, past {most}"
            );
            assert!(
                made <= METER_CHECK,
                "{what} at {n}: {made} reads made between two checks"
            );
            assert!(
                reads >= need,
                "{what} at {n}: counted {reads} reads of {need}"
            );
            assert!(
                checks >= reads / METER_CHECK && polls >= checks,
                "{what} at {n}: {checks} checks and {polls} polls for {reads} reads"
            );
            assert!(reads > last, "{what} at {n}: the reads grow with the input");
            last = reads;
        }
        assert!(
            last >= 2 * METER_CHECK,
            "{what}: the largest input checks the bounds"
        );
    }

    /// A context in which each of the literals `A_j(u)`, `j < lists`, has `per` premises
    /// `P_0(x) ∧ ... ∧ P_{side-2}(x) ∧ K(x) → A_j(u)` that share all body literals but the
    /// last, and the returned clause `A_0(u) ∧ ... → H(u)`.
    fn meter_fixture(
        mode: u8,
        lists: usize,
        per: usize,
        side: usize,
    ) -> (Index, DlRun, State, Clause) {
        let mut sig = Sig::new();
        let h = sig.class("H");
        let ps: Vec<Ex> = (0..side.saturating_sub(1))
            .map(|i| sig.class(&format!("P{i}")))
            .collect();
        let atoms: Vec<Ex> = (0..lists).map(|i| sig.class(&format!("A{i}"))).collect();
        let ks: Vec<Ex> = (0..lists * per)
            .map(|i| sig.class(&format!("K{i}")))
            .collect();
        let u = sig.ind("u");
        let (ix, _) = probe_ix(sig);
        let mut run = DlRun::new(false, Default::default());
        run.mrepair = mode;
        let lits: Vec<Lit> = atoms.iter().map(|&a| glit(&run, &ix, a, u)).collect();
        let gh = glit(&run, &ix, h, u);
        let mut st = State::default();
        for (j, &l) in lits.iter().enumerate() {
            for &k in &ks[j * per..(j + 1) * per] {
                let mut body: Vec<Lit> = ps.iter().map(|&p| Lit::x(p)).collect();
                body.push(Lit::x(k));
                let id = ds(&mut st).store.clauses.len() as u32;
                assert!(ds(&mut st).store.add(Clause::new(body, vec![l])).is_some());
                ds(&mut st).store.by_xl.entry(l).or_default().push(id);
            }
        }
        (ix, run, st, Clause::new(lits, vec![gh]))
    }

    /// The premise lists of a returned clause, read through one meter, with their pruning.
    fn meter_ret_found(mode: u8, lists: usize, per: usize, side: usize) -> usize {
        let (ix, run, st, c) = meter_fixture(mode, lists, per, side);
        let mut out = Stops::new(&run);
        let mut found = Found::default();
        let meter = Meter::checks();
        let mut guard = Guard::new(&mut out);
        assert!(ret_found(
            &ix, &st, &c, None, &meter, &mut found, &mut guard
        ));
        assert_eq!(found.products_len(), 1);
        drop(found);
        drop(guard);
        out.polls.get()
    }

    #[test]
    fn a_stop_at_a_check_of_the_meter_leaves_nothing_held() {
        // A refusal at each check of the bounds in turn, the meter's own checks and the
        // admissions alike, stops the step with nothing held and nothing pushed or sent.
        for mode in MODES {
            // the premise lists of a return, through the count pass, the admission, the
            // build pass and the pruning's signatures and comparisons, refused at every check
            let granted = meter_ret_found(mode, 1, 600, 2);
            assert!(granted >= 100, "mode {mode}: {granted}");
            let (ix, run, st, c) = meter_fixture(mode, 1, 600, 2);
            for k in 0..granted {
                let mut out = Stops::new(&run);
                out.refuse = true;
                out.after = k;
                let mut found = Found::default();
                let meter = Meter::checks();
                let _ = super::super::dl_rules::meter_probe::take_refused();
                let go = {
                    let mut guard = Guard::new(&mut out);
                    let go = ret_found(&ix, &st, &c, None, &meter, &mut found, &mut guard);
                    // the guard holds only what `found` keeps, the capacity of its
                    // products' slots, and none of the lists' payload
                    assert_eq!(
                        guard.bytes(),
                        found.held_bytes(),
                        "mode {mode} at {k}: held with the guard"
                    );
                    go
                };
                assert!(!go, "mode {mode} at {k}");
                assert_eq!(found.products_len(), 0, "mode {mode} at {k}");
                assert_eq!(out.held, 0, "mode {mode} at {k}");
                assert_eq!(
                    super::super::dl_rules::meter_probe::take_refused(),
                    0,
                    "mode {mode} at {k}: reads asked of a stopped meter"
                );
            }
            // the index and the holders of an offered clause
            let offer = |after: Option<usize>| {
                let mut sig = Sig::new();
                let h = sig.class("H");
                let atoms: Vec<Ex> = (0..4).map(|i| sig.class(&format!("A{i}"))).collect();
                let u = sig.ind("u");
                let (ix, _) = probe_ix(sig);
                let mut run = DlRun::new(false, Default::default());
                run.mrepair = mode;
                let ls: Vec<Lit> = atoms.iter().map(|&a| glit(&run, &ix, a, u)).collect();
                let c = Clause::new(ls.clone(), vec![glit(&run, &ix, h, u)]);
                let mut st = State::default();
                let id = ds(&mut st).store.clauses.len() as u32;
                assert!(ds(&mut st).store.add(c.clone()).is_some());
                let mut out = Stops::new(&run);
                let (_, mut m) = mtest(&mut st, &out);
                let hs: Vec<Ex> = (0..1200).map(|i| 1000 + i).collect();
                for &l in &ls {
                    m.holders.insert(l, hs.clone());
                    for &e in &hs {
                        m.hold_set.insert((e, l));
                    }
                }
                drop(m);
                if let Some(k) = after {
                    out.refuse = true;
                    out.after = k;
                }
                let _ = super::super::dl_rules::meter_probe::take();
                m_offer(&ix, &mut st, id, &c, &mut out);
                let refused = super::super::dl_rules::meter_probe::take_refused();
                let (reads, checks, _) = super::super::dl_rules::meter_probe::take();
                let sent = out
                    .sent
                    .iter()
                    .filter(|(_, c)| matches!(c, Concl::RRet(_)))
                    .count();
                (
                    out.polls.get(),
                    sent,
                    dl(&st).unwrap().store.interrupted,
                    out.held,
                    refused,
                    // a refusal that the meter makes leaves its reads at a check, and the
                    // index reads 16, so such a refusal falls in the holders' scan
                    checks > 0 && reads == checks * METER_CHECK,
                )
            };
            let (granted, sent, cut, _, _, _) = offer(None);
            assert!(
                !cut && sent == 1200 && granted >= 4,
                "mode {mode}: {granted}"
            );
            let mut in_scan = 0;
            for k in 0..granted {
                let (_, sent, cut, held, refused, scan) = offer(Some(k));
                // a stop in the scan sends none of the holders it collected, and a stop
                // between the deliveries sends fewer returns than there are holders
                if scan {
                    in_scan += 1;
                    assert!(cut && sent == 0 && held == 0, "mode {mode} at {k}: {sent}");
                } else {
                    assert!(
                        cut && sent < 1200 && held == 0,
                        "mode {mode} at {k}: {sent}"
                    );
                }
                assert_eq!(
                    refused, 0,
                    "mode {mode} at {k}: reads asked of a stopped meter"
                );
            }
            assert_eq!(
                in_scan,
                4 * 1200 / METER_CHECK,
                "mode {mode}: a refusal at each check of the holders' scan"
            );
        }
        // Join's premises on the default path
        let mut sig = Sig::new();
        let [b, z] = ["B", "Z"].map(|n| sig.class(n));
        let ks: Vec<Ex> = (0..3000).map(|i| sig.class(&format!("K{i}"))).collect();
        let u = sig.ind("u");
        let (ix, _) = probe_ix(sig);
        let run = DlRun::new(false, Default::default());
        let gb = glit(&run, &ix, b, u);
        let mut st = State::default();
        for &k in &ks {
            let id = ds(&mut st).store.clauses.len() as u32;
            assert!(
                ds(&mut st)
                    .store
                    .add(Clause::new(vec![Lit::x(k)], vec![gb]))
                    .is_some()
            );
            ds(&mut st).store.by_xl.entry(gb).or_default().push(id);
        }
        let target = Clause::new(vec![gb], vec![Lit::x(z)]);
        let join = |after: Option<usize>| {
            let mut out = Stops::new(&run);
            if let Some(k) = after {
                out.refuse = true;
                out.after = k;
            }
            let mut found = Found::default();
            let _ = super::super::dl_rules::meter_probe::take_refused();
            let go = {
                let mut guard = Guard::new(&mut out);
                let go = join_body(&ix, &st, &target, &mut found, &mut guard);
                assert_eq!(guard.bytes(), found.held_bytes(), "held with the guard");
                go
            };
            let refused = super::super::dl_rules::meter_probe::take_refused();
            (
                go,
                found.one_sides().len(),
                out.polls.get(),
                out.held,
                refused,
            )
        };
        let (go, n, granted, _, _) = join(None);
        assert!(go && n == 3000 && granted >= 2, "{granted}");
        for k in 0..granted {
            let (go, n, _, held, refused) = join(Some(k));
            assert!(!go && n < 3000 && held == 0 && refused == 0, "at {k}: {n}");
        }
    }

    #[test]
    fn the_premise_lists_of_a_return_check_the_bounds_at_a_fixed_count_of_reads() {
        for mode in MODES {
            meter_grows(
                "premises per literal",
                METER_CHECK,
                [256, 512, 1024, 2048],
                |n| (2 * n + n * (n - 1) / 2, meter_ret_found(mode, 1, n, 2)),
            );
            meter_grows("premise length", METER_CHECK, [32, 64, 128, 256], |n| {
                let body = if mode & MREPAIR_CF != 0 {
                    2 * 32 * n
                } else {
                    0
                };
                (32 * 31 / 2 + body, meter_ret_found(mode, 1, 32, n))
            });
            meter_grows("returned body", METER_CHECK, [512, 1024, 2048, 4096], |n| {
                (4 * n, meter_ret_found(mode, n, 1, 1))
            });
            // one premise of n literals, sized from the count of its head and copied in
            // spans of the meter's cadence
            meter_grows(
                "one wide premise",
                METER_CHECK,
                [512, 1024, 2048, 4096],
                |n| (n, meter_ret_found(mode, 1, 1, n)),
            );
            // a late premise on the last of n body literals, the first of which has no
            // premise: the search for its literal reads the body
            meter_grows(
                "late premise's literal",
                METER_CHECK,
                [1024, 2048, 4096, 8192],
                |n| {
                    let (ix, run, st, c) = meter_fixture(mode, n, 0, 1);
                    let last = *c.body().last().unwrap();
                    let prem = unit();
                    let mut out = Stops::new(&run);
                    let mut found = Found::default();
                    let meter = Meter::checks();
                    {
                        let mut guard = Guard::new(&mut out);
                        assert!(ret_found(
                            &ix,
                            &st,
                            &c,
                            Some((last, &prem)),
                            &meter,
                            &mut found,
                            &mut guard
                        ));
                    }
                    assert_eq!(found.products_len(), 0);
                    (n, out.polls.get())
                },
            );
        }
    }

    #[test]
    fn a_returned_clause_s_index_ends_at_a_refused_read() {
        use super::super::dl_rules::meter_probe;
        // A returned clause of n body literals, none with a premise in the context: a
        // refusal while the clause is listed under its body literals leaves the rest
        // unlisted, asks nothing more of the meter and holds nothing.
        for mode in MODES {
            let n = 4 * METER_CHECK;
            let ret = |after: Option<usize>| {
                let (ix, run, mut st, c) = meter_fixture(mode, n, 0, 1);
                let _ = ds(&mut st);
                let cid = run.table.push(c);
                let mut out = Stops::new(&run);
                if let Some(k) = after {
                    out.refuse = true;
                    out.after = k;
                }
                let _ = meter_probe::take_refused();
                let _ = rret(&ix, &mut st, cid, &mut out);
                let refused = meter_probe::take_refused();
                let listed = dl(&st)
                    .and_then(|x| {
                        mrep_peek(x, &out, |m| {
                            m.rets.values().filter(|v| v.contains(&cid)).count()
                        })
                    })
                    .unwrap_or(0);
                (
                    out.polls.get(),
                    dl(&st).is_some_and(|x| x.store.interrupted),
                    out.held,
                    listed,
                    refused,
                )
            };
            let (granted, cut, _, listed, _) = ret(None);
            assert!(
                !cut && listed == n && granted >= 8,
                "mode {mode}: {granted}"
            );
            let mut partial = 0;
            for k in 0..granted {
                let (_, cut, held, listed, refused) = ret(Some(k));
                assert!(cut && held == 0, "mode {mode} at {k}");
                assert_eq!(
                    refused, 0,
                    "mode {mode} at {k}: reads asked of a stopped meter"
                );
                if listed > 0 && listed < n {
                    partial += 1;
                }
            }
            assert!(
                partial >= 3,
                "mode {mode}: {partial} stops inside the index"
            );
        }
    }

    #[test]
    fn pruning_reads_each_side_s_literals_and_ends_at_a_refused_read() {
        // Two sides of n literals each whose signatures differ, so that one comparison
        // decides them: the signatures and the tests of order read every literal.
        for n in [64, 512, 4096] {
            let side =
                |o: u32| -> Side { ((0..n as u32).map(|i| Lit::x(o + i)).collect(), Vec::new()) };
            let mut l = vec![side(0), side(1 << 20)];
            let mut reads = 0usize;
            assert!(super::super::dl_rules::prune_with(&mut l, &mut |k| {
                reads += k;
                true
            }));
            assert_eq!(l.len(), 2, "{n}");
            assert!(reads >= 4 * n, "{n}: {reads} reads");
            let mut l = vec![side(0), side(1 << 20)];
            let mut asked = 0usize;
            assert!(!super::super::dl_rules::prune_with(&mut l, &mut |_| {
                asked += 1;
                false
            }));
            assert_eq!(asked, 1, "{n}: a refused read ends the pruning");
        }
    }

    #[test]
    fn a_late_premise_s_replay_checks_the_bounds_at_a_fixed_count_of_reads() {
        for mode in MODES {
            meter_grows(
                "returns per late premise",
                METER_CHECK,
                [512, 1024, 2048, 4096],
                |n| {
                    let late = late_replay(mode, n, 2, true);
                    assert!(!late.interrupted && late.held == 0, "{late:?}");
                    (2 * n, late.polls)
                },
            );
        }
    }

    #[test]
    fn the_index_of_an_offered_clause_checks_the_bounds_at_a_fixed_count_of_reads() {
        for mode in MODES {
            let offer = |holders: usize, body: usize| {
                let mut sig = Sig::new();
                let h = sig.class("H");
                let atoms: Vec<Ex> = (0..body).map(|i| sig.class(&format!("A{i}"))).collect();
                let u = sig.ind("u");
                let (ix, _) = probe_ix(sig);
                let mut run = DlRun::new(false, Default::default());
                run.mrepair = mode;
                let ls: Vec<Lit> = atoms.iter().map(|&a| glit(&run, &ix, a, u)).collect();
                let c = Clause::new(ls.clone(), vec![glit(&run, &ix, h, u)]);
                let mut st = State::default();
                let id = ds(&mut st).store.clauses.len() as u32;
                assert!(ds(&mut st).store.add(c.clone()).is_some());
                let mut out = Stops::new(&run);
                let (_, mut m) = mtest(&mut st, &out);
                let hs: Vec<Ex> = (0..holders as Ex).map(|i| 1000 + i).collect();
                for &l in &ls {
                    m.holders.insert(l, hs.clone());
                    for &e in &hs {
                        m.hold_set.insert((e, l));
                    }
                }
                drop(m);
                m_offer(&ix, &mut st, id, &c, &mut out);
                assert!(!dl(&st).unwrap().store.interrupted);
                let sent = out
                    .sent
                    .iter()
                    .filter(|(_, c)| matches!(c, Concl::RRet(_)))
                    .count();
                assert_eq!(sent, holders);
                out.polls.get()
            };
            meter_grows("holders", METER_CHECK, [512, 1024, 2048, 4096], |n| {
                (4 * n, offer(n, 4))
            });
            meter_grows("offered body", METER_CHECK, [512, 1024, 2048, 4096], |n| {
                (3 * n, offer(1, n))
            });
        }
    }

    #[test]
    fn the_diagnostic_s_redundancy_test_checks_the_bounds_at_a_fixed_count_of_reads() {
        let held = |n: usize| {
            let mut sig = Sig::new();
            let [h, z] = ["H", "Z"].map(|n| sig.class(n));
            let ks: Vec<Ex> = (0..n).map(|i| sig.class(&format!("K{i}"))).collect();
            let u = sig.ind("u");
            let (ix, _) = probe_ix(sig);
            let run = DlRun::new(false, Default::default());
            let gh = glit(&run, &ix, h, u);
            let mut st = State::default();
            for &k in &ks {
                assert!(
                    ds(&mut st)
                        .store
                        .add(Clause::new(vec![Lit::x(k)], vec![gh]))
                        .is_some()
                );
            }
            let lists = [vec![(vec![Lit::x(z)], vec![])]];
            let polls = std::cell::Cell::new(0);
            let mut poll = |_| {
                polls.set(polls.get() + 1);
                true
            };
            let mut rd = Reads::new(&mut poll);
            let got = products_held(&ix, &st, &lists, &[gh], &run.lits, &mut rd);
            assert_eq!(got, Some(false), "no stored clause subsumes the product");
            assert!(rd.end());
            polls.get()
        };
        meter_grows(
            "stored clauses",
            METER_CHECK,
            [1024, 2048, 4096, 8192],
            |n| (n, held(n)),
        );
        // A product whose head holds `n` distinct equalities and no inequality: the test of
        // a tautology searches the head for each equality's inequality, `n * n` reads that
        // meet the checks as they go.
        let eqs = |n: usize, stop: Option<usize>| {
            let run = DlRun::new(false, Default::default());
            let ix = probe_ix(Sig::new()).0;
            let mut st = State::default();
            let _ = ds(&mut st);
            let head: Vec<Lit> = (1..=n as Ex)
                .map(|f| {
                    match Lit::eq(
                        super::super::dl_clause::Term::Fun(f),
                        super::super::dl_clause::Term::Y,
                    ) {
                        Made::Lit(l) => l,
                        _ => panic!("an equality"),
                    }
                })
                .collect();
            let lists = [vec![unit()]];
            let polls = std::cell::Cell::new(0);
            let mut poll = |_| {
                polls.set(polls.get() + 1);
                stop.is_none_or(|k| polls.get() <= k)
            };
            let mut rd = Reads::new(&mut poll);
            let got = products_held(&ix, &st, &lists, &head, &run.lits, &mut rd);
            if got.is_some() {
                assert!(rd.end());
            }
            (got, polls.get())
        };
        meter_grows("equality head", METER_CHECK, [256, 512, 1024, 2048], |n| {
            let (got, polls) = eqs(n, None);
            assert_eq!(
                got,
                Some(false),
                "{n}: no tautology and nothing subsumes it"
            );
            (n * n, polls)
        });
        use super::super::dl_rules::meter_probe;
        // a granted test reads the choice, the copy of the head, its filter and its removal
        // of repeats, the nested search, the walk over the head, the signature and the
        // store's search of the head, each of them in full
        let n = 256;
        let _ = meter_probe::take();
        assert_eq!(eqs(n, None).0, Some(false));
        assert_eq!(meter_probe::take().0, WORK_READS + 7 * n + n * n);
        // a stop at the first check inside the test of a tautology ends it there
        let n = 4096;
        // a choice, the copy of the head and its normalization come before the test
        let before = WORK_READS + 3 * n;
        let k = before / METER_CHECK;
        let _ = meter_probe::take();
        let _ = meter_probe::take_gap();
        let (got, polls) = eqs(n, Some(k));
        let refused = meter_probe::take_refused();
        let (reads, _, most) = meter_probe::take();
        let made = meter_probe::take_gap();
        assert_eq!(got, None, "the stop ends the test");
        assert_eq!(polls, k + 1, "no check after the stop");
        assert_eq!(
            reads,
            (k + 1) * METER_CHECK,
            "the stop falls inside the test"
        );
        assert!(reads > before && reads < before + n * n);
        assert_eq!(most, METER_CHECK);
        assert!(made <= METER_CHECK, "{made} reads made between two checks");
        assert_eq!(refused, 0, "reads asked of a stopped meter");
        // A product whose body holds `n` distinct literals below the one literal of its
        // head: the test of a tautology walks the whole sorted body to compare the head
        // literal with it, a read for each step.
        let disjoint = |n: usize, stop: Option<usize>| {
            let run = DlRun::new(false, Default::default());
            let ix = probe_ix(Sig::new()).0;
            let mut st = State::default();
            let _ = ds(&mut st);
            let body: Vec<Lit> = (0..n as Ex).map(|i| Lit::x(1000 + i)).collect();
            let head = [Lit::x(1000 + n as Ex)];
            let lists = [vec![(body, vec![])]];
            let polls = std::cell::Cell::new(0);
            let mut poll = |_| {
                polls.set(polls.get() + 1);
                stop.is_none_or(|k| polls.get() <= k)
            };
            let mut rd = Reads::new(&mut poll);
            let got = products_held(&ix, &st, &lists, &head, &run.lits, &mut rd);
            if got.is_some() {
                assert!(rd.end());
            }
            (got, polls.get())
        };
        let n = 4096;
        let _ = meter_probe::take();
        assert_eq!(
            disjoint(n, None).0,
            Some(false),
            "no tautology and nothing subsumes it"
        );
        // the choice, the copies, the filters, the removals of repeats, the nested search,
        // the walk, the signature and the store's search of the head
        assert_eq!(meter_probe::take().0, WORK_READS + 5 * n + 7);
        // the walk's steps past the body literals follow every other read of the
        // normalization and the walk's read of the head literal
        let before = WORK_READS + 3 * n + 5;
        let k = before / METER_CHECK;
        let _ = meter_probe::take();
        let _ = meter_probe::take_gap();
        let (got, polls) = disjoint(n, Some(k));
        let refused = meter_probe::take_refused();
        let (reads, _, most) = meter_probe::take();
        let made = meter_probe::take_gap();
        assert_eq!(got, None, "the stop ends the test");
        assert_eq!(polls, k + 1, "no check after the stop");
        assert_eq!(
            reads,
            (k + 1) * METER_CHECK,
            "the stop falls inside the walk"
        );
        assert!(
            reads > before && reads <= before + n,
            "{reads} after {before}"
        );
        assert_eq!(most, METER_CHECK);
        assert!(made <= METER_CHECK, "{made} reads made between two checks");
        assert_eq!(refused, 0, "reads asked of a stopped meter");
    }

    #[test]
    fn the_rooted_rules_premise_lists_check_the_bounds_at_a_fixed_count_of_reads() {
        // Join's premises over a ground body literal, on the default path
        let join = |n: usize| {
            let mut sig = Sig::new();
            let [b, z] = ["B", "Z"].map(|n| sig.class(n));
            let ks: Vec<Ex> = (0..n).map(|i| sig.class(&format!("K{i}"))).collect();
            let u = sig.ind("u");
            let (ix, _) = probe_ix(sig);
            let run = DlRun::new(false, Default::default());
            let gb = glit(&run, &ix, b, u);
            let mut st = State::default();
            for &k in &ks {
                let id = ds(&mut st).store.clauses.len() as u32;
                assert!(
                    ds(&mut st)
                        .store
                        .add(Clause::new(vec![Lit::x(k)], vec![gb]))
                        .is_some()
                );
                ds(&mut st).store.by_xl.entry(gb).or_default().push(id);
            }
            let target = Clause::new(vec![gb], vec![Lit::x(z)]);
            let mut out = Stops::new(&run);
            let mut guard = Guard::new(&mut out);
            let mut found = Found::default();
            assert!(join_body(&ix, &st, &target, &mut found, &mut guard));
            assert_eq!(found.one_sides().len(), n);
            drop(found);
            drop(guard);
            out.polls.get()
        };
        meter_grows(
            "Join's premises",
            METER_CHECK,
            [1024, 2048, 4096, 8192],
            |n| (n, join(n)),
        );
        // a given clause of n ground body literals with no premise in the store
        meter_grows("Join's body", METER_CHECK, [1024, 2048, 4096, 8192], |n| {
            let mut sig = Sig::new();
            let z = sig.class("Z");
            let bs: Vec<Ex> = (0..n).map(|i| sig.class(&format!("B{i}"))).collect();
            let u = sig.ind("u");
            let (ix, _) = probe_ix(sig);
            let run = DlRun::new(false, Default::default());
            let body: Vec<Lit> = bs.iter().map(|&b| glit(&run, &ix, b, u)).collect();
            let mut st = State::default();
            let _ = ds(&mut st);
            let target = Clause::new(body, vec![Lit::x(z)]);
            let mut out = Stops::new(&run);
            let mut found = Found::default();
            {
                let mut guard = Guard::new(&mut out);
                assert!(join_body(&ix, &st, &target, &mut found, &mut guard));
            }
            assert!(found.one_sides().is_empty());
            (n, out.polls.get())
        });
    }

    /// A context in which the literal `A(u)` has one stored premise `K_0(x) ∧ ... ∧
    /// K_{n-1}(x) → A(u)`, and the ontology clause D ∧ A → H, with the classes A and D, the
    /// constant u and the literal A(u).
    fn wide_partner(n: usize) -> (Index, DlRun, State, Ex, Ex, u32, Lit) {
        let mut sig = Sig::new();
        let [a, d, h] = ["A", "D", "H"].map(|n| sig.class(n));
        let ks: Vec<Ex> = (0..n).map(|i| sig.class(&format!("K{i}"))).collect();
        let u = sig.ind("u");
        sig.dl.clauses.push((vec![d, a], vec![h]));
        let (ix, _) = probe_ix(sig);
        let run = DlRun::new(false, Default::default());
        let ga = glit(&run, &ix, a, u);
        let mut st = State::default();
        let body: Vec<Lit> = ks.iter().map(|&k| Lit::x(k)).collect();
        let id = ds(&mut st).store.clauses.len() as u32;
        assert!(ds(&mut st).store.add(Clause::new(body, vec![ga])).is_some());
        ds(&mut st).store.by_xl.entry(ga).or_default().push(id);
        let RTerm::C(cu) = c(u, &ix) else {
            unreachable!()
        };
        (ix, run, st, a, d, cu, ga)
    }

    #[test]
    fn a_wide_step_makes_no_more_than_a_check_s_reads_between_two_checks() {
        // Each step here reads one premise or head of n literals, which it scans or copies
        // in spans of the meter's cadence: the harness counts the reads where the step makes
        // them, so that a step that counted its reads before it made them all would fail.
        let prem: Side = (vec![Lit::x(0)], vec![]);
        // the pruning of two sides of n literals, through a meter on a sink
        let run = DlRun::new(false, Default::default());
        meter_grows(
            "a wide side's pruning",
            METER_CHECK,
            [1024, 2048, 4096, 8192],
            |n| {
                let side =
                    |o: u32| -> Side { ((0..n as u32).map(|i| Lit::x(o + i)).collect(), vec![]) };
                let mut l = vec![side(0), side(1 << 20)];
                let out = Stops::new(&run);
                let meter = Meter::checks();
                assert!(super::super::dl_rules::prune_with(&mut l, &mut |k| meter.read(k, &out)));
                assert_eq!(l.len(), 2);
                (4 * n, out.polls.get())
            },
        );
        // Hyper's partner of n body literals, through the push of partners and through Hyper
        meter_grows(
            "a wide partner pushed",
            METER_CHECK,
            [1024, 2048, 4096, 8192],
            |n| {
                let (ix, run, mut st, a, _, u, _) = wide_partner(n);
                let mut out = Stops::new(&run);
                let mut found = Found::default();
                {
                    let mut g = Guard::new(&mut out);
                    assert!(push_partners_admitted(
                        &ix, &mut st, &mut g, a, u, None, false, &prem, &mut found,
                    ));
                    assert_eq!(g.bytes(), found.held_bytes());
                }
                assert_eq!(found.one_sides().len(), 1);
                (n, out.polls.get())
            },
        );
        meter_grows(
            "a wide partner of Hyper",
            METER_CHECK,
            [1024, 2048, 4096, 8192],
            |n| {
                let (ix, run, mut st, _, d, u, _) = wide_partner(n);
                let mut out = Stops::new(&run);
                let mut found = Found::default();
                {
                    let mut g = Guard::new(&mut out);
                    assert!(hyper_at(
                        &ix, &mut st, &mut g, d, u, &prem, &mut found, false
                    ));
                    assert_eq!(g.bytes(), found.held_bytes());
                }
                assert_eq!(found.products_len(), 1);
                (n, out.polls.get())
            },
        );
        // Hyper's fixed premise of n body literals on D(u), with a partner of one literal
        // for A(u), which the build of the product's lists copies in spans
        use super::super::dl_rules::meter_probe;
        let fixed = |n: usize, after: Option<usize>| {
            let (ix, run, mut st, _, d, u, _) = wide_partner(1);
            let wide: Side = (
                (0..n as Ex).map(|i| Lit::x((1 << 20) + i)).collect(),
                vec![],
            );
            let mut out = Stops::new(&run);
            if let Some(k) = after {
                out.refuse = true;
                out.after = k;
            }
            let mut found = Found::default();
            let _ = meter_probe::take_refused();
            let go = {
                let mut g = Guard::new(&mut out);
                let go = hyper_at(&ix, &mut st, &mut g, d, u, &wide, &mut found, false);
                assert_eq!(g.bytes(), found.held_bytes(), "held with the guard");
                go
            };
            let refused = meter_probe::take_refused();
            (go, found.products_len(), out.polls.get(), out.held, refused)
        };
        meter_grows(
            "a wide fixed premise of Hyper",
            METER_CHECK,
            [1024, 2048, 4096, 8192],
            |n| {
                let (go, prods, polls, held, _) = fixed(n, None);
                assert!(go && prods == 1 && held == 0, "{n}");
                (n, polls)
            },
        );
        // A refusal at each check leaves nothing held or pushed. Hyper reads fewer than a
        // check's reads besides the copy, as a granted run with a premise of one literal
        // shows, so a refusal that the meter makes, with its reads at a check, past that
        // run's reads and within the copy's, falls inside the copy.
        let _ = meter_probe::take();
        let _ = fixed(1, None);
        let (rest, _, _) = meter_probe::take();
        assert!(rest < METER_CHECK, "{rest} reads besides the copy");
        let n = 3 * METER_CHECK;
        let (_, _, granted, _, _) = fixed(n, None);
        let mut in_copy = 0;
        for k in 0..granted {
            let _ = meter_probe::take();
            let (go, prods, _, held, refused) = fixed(n, Some(k));
            let (reads, checks, _) = meter_probe::take();
            assert!(
                !go && prods == 0 && held == 0 && refused == 0,
                "the fixed premise at {k}"
            );
            if checks > 0 && reads == checks * METER_CHECK {
                assert!(
                    reads > rest && reads <= n,
                    "the fixed premise at {k}: {reads}"
                );
                in_copy += 1;
            }
        }
        assert_eq!(
            in_copy,
            n / METER_CHECK,
            "a refusal at each check inside the copy"
        );
        // A wide gbody-cut partner of Hyper whose head holds A(u) plus n ground atoms with
        // no dominated local literal: `for_each_partner_at_mode` rejects it without invoking
        // the visitor, yet must meter every head literal and stop cleanly on refusal.
        let wide_rejected = |n: usize, after: Option<usize>| {
            let mut sig = Sig::new();
            let [a, d, g, h] = ["A", "D", "G", "H"].map(|n| sig.class(n));
            let ks: Vec<Ex> = (0..n).map(|i| sig.class(&format!("K{i}"))).collect();
            let u = sig.ind("u");
            let v = sig.ind("v");
            sig.dl.clauses.push((vec![d, a], vec![h]));
            let (ix, _) = probe_ix(sig);
            let run = DlRun::new(false, Default::default());
            let ga = glit(&run, &ix, a, u);
            let gv = glit(&run, &ix, g, v);
            let mut head = Vec::with_capacity(n + 1);
            head.push(ga);
            head.extend(ks.iter().map(|&k| glit(&run, &ix, k, u)));
            let mut st = State::default();
            let id = ds(&mut st).store.clauses.len() as u32;
            assert!(ds(&mut st).store.add(Clause::new(vec![gv], head)).is_some());
            ds(&mut st).store.clauses[id as usize].gbody = true;
            ds(&mut st).store.by_xl.entry(ga).or_default().push(id);
            let RTerm::C(cu) = c(u, &ix) else {
                unreachable!()
            };
            let mut out = Stops::new(&run);
            if let Some(k) = after {
                out.refuse = true;
                out.after = k;
            }
            let mut found = Found::default();
            let _ = meter_probe::take_refused();
            let _ = meter_probe::take_gap();
            let empty_prem = unit();
            let go = {
                let mut g = Guard::new(&mut out);
                let go = hyper_at(&ix, &mut st, &mut g, d, cu, &empty_prem, &mut found, false);
                assert_eq!(g.bytes(), found.held_bytes(), "held with the guard");
                go
            };
            let refused = meter_probe::take_refused();
            let gap = meter_probe::take_gap();
            (
                go,
                found.products_len(),
                out.polls.get(),
                out.held,
                refused,
                gap,
            )
        };
        meter_grows(
            "a wide rejected partner of Hyper",
            METER_CHECK,
            [1024, 2048, 4096, 8192],
            |n| {
                let (go, prods, polls, held, refused, gap) = wide_rejected(n, None);
                assert!(
                    go && prods == 0 && held == 0 && refused == 0 && gap <= METER_CHECK,
                    "{n}: go={go} prods={prods} held={held} refused={refused} gap={gap}"
                );
                (n, polls)
            },
        );
        let n = 3 * METER_CHECK;
        let (_, _, granted, _, _, _) = wide_rejected(n, None);
        assert!(granted >= 3, "{granted}");
        for k in 0..granted {
            let _ = meter_probe::take();
            let (go, prods, _, held, refused, gap) = wide_rejected(n, Some(k));
            let (reads, checks, _) = meter_probe::take();
            assert!(
                !go && prods == 0
                    && held == 0
                    && refused == 0
                    && gap <= METER_CHECK
                    && checks == k + 1
                    && reads == (k + 1) * METER_CHECK,
                "wide rejected partner at {k}: go={go} prods={prods} held={held} refused={refused} gap={gap} reads={reads} checks={checks}"
            );
        }
        // A wide 3+-body Hyper rule with a cut, non-dominated given premise and absent
        // postings for every other body atom: the uncut product is skipped, so the
        // `dom_pos` loop must still meter every body position and stop cleanly on refusal.
        let wide_absent_body = |n: usize, after: Option<usize>| {
            let mut sig = Sig::new();
            let [d, g, h] = ["D", "G", "H"].map(|n| sig.class(n));
            let ks: Vec<Ex> = (0..n).map(|i| sig.class(&format!("K{i}"))).collect();
            let u = sig.ind("u");
            let v = sig.ind("v");
            let mut body = Vec::with_capacity(n + 1);
            body.push(d);
            body.extend_from_slice(&ks);
            sig.dl.clauses.push((body, vec![h]));
            let (ix, _) = probe_ix(sig);
            let run = DlRun::new(false, Default::default());
            let gv = glit(&run, &ix, g, v);
            let mut st = State::default();
            let _ = ds(&mut st);
            let RTerm::C(cu) = c(u, &ix) else {
                unreachable!()
            };
            let mut out = Stops::new(&run);
            if let Some(k) = after {
                out.refuse = true;
                out.after = k;
            }
            let mut found = Found::default();
            let _ = meter_probe::take_refused();
            let _ = meter_probe::take_gap();
            let cut_prem: Side = (vec![gv], Vec::new());
            let go = {
                let mut g = Guard::new(&mut out);
                let go = hyper_at(&ix, &mut st, &mut g, d, cu, &cut_prem, &mut found, true);
                assert_eq!(g.bytes(), found.held_bytes(), "held with the guard");
                go
            };
            let refused = meter_probe::take_refused();
            let gap = meter_probe::take_gap();
            (
                go,
                found.products_len(),
                out.polls.get(),
                out.held,
                refused,
                gap,
            )
        };
        meter_grows(
            "a wide 3+-body Hyper rule with absent postings",
            METER_CHECK,
            [1024, 2048, 4096, 8192],
            |n| {
                let (go, prods, polls, held, refused, gap) = wide_absent_body(n, None);
                assert!(
                    go && prods == 0 && held == 0 && refused == 0 && gap <= METER_CHECK,
                    "{n}: go={go} prods={prods} held={held} refused={refused} gap={gap}"
                );
                (n, polls)
            },
        );
        let n = 3 * METER_CHECK;
        let (_, _, granted, _, _, _) = wide_absent_body(n, None);
        assert!(granted >= 3, "{granted}");
        for k in 0..granted {
            let _ = meter_probe::take();
            let (go, prods, _, held, refused, gap) = wide_absent_body(n, Some(k));
            let (reads, checks, _) = meter_probe::take();
            assert!(
                !go && prods == 0
                    && held == 0
                    && refused == 0
                    && gap <= METER_CHECK
                    && checks == k + 1
                    && reads == (k + 1) * METER_CHECK,
                "wide absent Hyper body at {k}: go={go} prods={prods} held={held} refused={refused} gap={gap} reads={reads} checks={checks}"
            );
        }
        // Join's premise of n body literals on the ground literal of a given clause
        let join = |n: usize, after: Option<usize>| {
            let mut sig = Sig::new();
            let [b, z] = ["B", "Z"].map(|n| sig.class(n));
            let ks: Vec<Ex> = (0..n).map(|i| sig.class(&format!("K{i}"))).collect();
            let u = sig.ind("u");
            let (ix, _) = probe_ix(sig);
            let run = DlRun::new(false, Default::default());
            let gb = glit(&run, &ix, b, u);
            let mut st = State::default();
            let body: Vec<Lit> = ks.iter().map(|&k| Lit::x(k)).collect();
            let id = ds(&mut st).store.clauses.len() as u32;
            assert!(ds(&mut st).store.add(Clause::new(body, vec![gb])).is_some());
            ds(&mut st).store.by_xl.entry(gb).or_default().push(id);
            let target = Clause::new(vec![gb], vec![Lit::x(z)]);
            let mut out = Stops::new(&run);
            if let Some(k) = after {
                out.refuse = true;
                out.after = k;
            }
            let mut found = Found::default();
            let _ = super::super::dl_rules::meter_probe::take_refused();
            let go = {
                let mut g = Guard::new(&mut out);
                let go = join_body(&ix, &st, &target, &mut found, &mut g);
                assert_eq!(g.bytes(), found.held_bytes(), "held with the guard");
                go
            };
            let refused = super::super::dl_rules::meter_probe::take_refused();
            (
                go,
                found.one_sides().len(),
                out.polls.get(),
                out.held,
                refused,
            )
        };
        meter_grows(
            "a wide premise of Join",
            METER_CHECK,
            [1024, 2048, 4096, 8192],
            |n| {
                let (go, sides, polls, held, _) = join(n, None);
                assert!(go && sides == 1 && held == 0, "{n}");
                (n, polls)
            },
        );
        // a refusal at each check, the copy's among them, leaves nothing held or pushed
        let n = 3 * METER_CHECK;
        let (_, _, granted, _, _) = join(n, None);
        assert!(granted >= 3, "{granted}");
        for k in 0..granted {
            let (go, sides, _, held, refused) = join(n, Some(k));
            assert!(
                !go && sides == 0 && held == 0 && refused == 0,
                "Join at {k}"
            );
        }
        for mode in MODES {
            // a returned clause whose head holds n literals, which the product's base copies
            meter_grows(
                "a wide returned head",
                METER_CHECK,
                [1024, 2048, 4096, 8192],
                |n| {
                    let mut sig = Sig::new();
                    let [a, k] = ["A", "K"].map(|n| sig.class(n));
                    let hs: Vec<Ex> = (0..n).map(|i| sig.class(&format!("H{i}"))).collect();
                    let u = sig.ind("u");
                    let (ix, _) = probe_ix(sig);
                    let mut run = DlRun::new(false, Default::default());
                    run.mrepair = mode;
                    let ga = glit(&run, &ix, a, u);
                    let head: Vec<Lit> = hs.iter().map(|&h| glit(&run, &ix, h, u)).collect();
                    let mut st = State::default();
                    let id = ds(&mut st).store.clauses.len() as u32;
                    assert!(
                        ds(&mut st)
                            .store
                            .add(Clause::new(vec![Lit::x(k)], vec![ga]))
                            .is_some()
                    );
                    ds(&mut st).store.by_xl.entry(ga).or_default().push(id);
                    let c = Clause::new(vec![ga], head);
                    let mut out = Stops::new(&run);
                    let mut found = Found::default();
                    let meter = Meter::checks();
                    {
                        let mut g = Guard::new(&mut out);
                        assert!(ret_found(&ix, &st, &c, None, &meter, &mut found, &mut g));
                    }
                    assert_eq!(found.products_len(), 1, "mode {mode}");
                    (n, out.polls.get())
                },
            );
            if mode & MREPAIR_CF == 0 {
                continue;
            }
            // M-send's late premise with a body of n literals, none ground, which
            // M-return-cf tests before the replay
            meter_grows(
                "a wide late premise",
                METER_CHECK,
                [1024, 2048, 4096, 8192],
                |n| {
                    let mut sig = Sig::new();
                    let [a, k] = ["A", "K"].map(|n| sig.class(n));
                    let u = sig.ind("u");
                    let (ix, root) = probe_ix(sig);
                    let mut run = DlRun::new(false, Default::default());
                    run.mrepair = mode;
                    let ga = glit(&run, &ix, a, u);
                    let mut st = State::default();
                    let _ = ds(&mut st);
                    let late: Side = ((1..=n as Ex).map(Lit::x).collect(), vec![]);
                    let mut out = Stops::new(&run);
                    assert!(
                        m_note(&ix, root, k, &mut st, ga, &late, &mut out),
                        "mode {mode}"
                    );
                    (n, out.polls.get())
                },
            );
        }
    }

    /// A context in which the literal `A(u)` has `n` stored premises `K_i(x) → A(u)`, none a
    /// fact, the literal and the constant u.
    fn wide_index(n: usize) -> (Index, DlRun, State, Ex, Ex, u32, Lit) {
        let mut sig = Sig::new();
        let [a, d, h] = ["A", "D", "H"].map(|n| sig.class(n));
        let ks: Vec<Ex> = (0..n).map(|i| sig.class(&format!("K{i}"))).collect();
        let u = sig.ind("u");
        sig.dl.clauses.push((vec![d, a], vec![h]));
        let (ix, _) = probe_ix(sig);
        let run = DlRun::new(false, Default::default());
        let ga = glit(&run, &ix, a, u);
        let mut st = State::default();
        for &k in &ks {
            let id = ds(&mut st).store.clauses.len() as u32;
            assert!(
                ds(&mut st)
                    .store
                    .add(Clause::new(vec![Lit::x(k)], vec![ga]))
                    .is_some()
            );
            ds(&mut st).store.by_xl.entry(ga).or_default().push(id);
        }
        let RTerm::C(cu) = c(u, &ix) else {
            unreachable!()
        };
        (ix, run, st, a, d, cu, ga)
    }

    #[test]
    fn a_refused_read_ends_the_scan_that_made_it() {
        use super::super::dl_rules::meter_probe;
        // The search for a fact of A(u) over a wide index of premises that are no facts: a
        // refusal at any check returns at once, with no read asked of the stopped meter and
        // no entry read past the check.
        let n = 4 * METER_CHECK + 100;
        let (ix, run, st, a, _, u, _) = wide_index(n);
        let fact = |after: Option<usize>| {
            let mut out = Stops::new(&run);
            if let Some(k) = after {
                out.refuse = true;
                out.after = k;
            }
            let _ = meter_probe::take();
            let meter = Meter::checks();
            let got = has_fact_at(&ix, &st, &out, &meter, a, u);
            let refused = meter_probe::take_refused();
            let (reads, _, _) = meter_probe::take();
            (got, meter.stopped(), refused, reads, out.polls.get())
        };
        let (got, stopped, refused, reads, granted) = fact(None);
        assert!(!got && !stopped && refused == 0 && reads == n, "{reads}");
        assert_eq!(granted, n / METER_CHECK);
        for k in 0..granted {
            let (got, stopped, refused, reads, _) = fact(Some(k));
            assert!(!got && stopped, "at {k}");
            assert_eq!(refused, 0, "at {k}: reads asked of a stopped meter");
            assert_eq!(reads, (k + 1) * METER_CHECK, "at {k}");
        }
        // The index of a wide offered clause: a refusal while the clause is indexed leaves
        // the rest of its body unindexed, sends nothing and holds nothing.
        for mode in MODES {
            let n = 4 * METER_CHECK;
            let offer = |after: Option<usize>| {
                let mut sig = Sig::new();
                let h = sig.class("H");
                let atoms: Vec<Ex> = (0..n).map(|i| sig.class(&format!("A{i}"))).collect();
                let u = sig.ind("u");
                let (ix, _) = probe_ix(sig);
                let mut run = DlRun::new(false, Default::default());
                run.mrepair = mode;
                let ls: Vec<Lit> = atoms.iter().map(|&a| glit(&run, &ix, a, u)).collect();
                let c = Clause::new(ls.clone(), vec![glit(&run, &ix, h, u)]);
                let mut st = State::default();
                let id = ds(&mut st).store.clauses.len() as u32;
                assert!(ds(&mut st).store.add(c.clone()).is_some());
                let mut out = Stops::new(&run);
                let (_, mut m) = mtest(&mut st, &out);
                for &l in &ls {
                    m.holders.insert(l, vec![1000]);
                    m.hold_set.insert((1000, l));
                }
                drop(m);
                if let Some(k) = after {
                    out.refuse = true;
                    out.after = k;
                }
                let _ = meter_probe::take();
                m_offer(&ix, &mut st, id, &c, &mut out);
                let refused = meter_probe::take_refused();
                let indexed = mrep_get(dl(&st).unwrap(), &out)
                    .unwrap()
                    .gbody
                    .values()
                    .filter(|v| v.contains(&id))
                    .count();
                (
                    out.polls.get(),
                    out.sent.len(),
                    dl(&st).unwrap().store.interrupted,
                    out.held,
                    indexed,
                    refused,
                )
            };
            let (granted, sent, cut, _, indexed, _) = offer(None);
            assert!(!cut && sent == 1 && indexed == n, "mode {mode}: {granted}");
            let mut partial = 0;
            for k in 0..granted {
                let (_, sent, cut, held, indexed, refused) = offer(Some(k));
                assert!(cut && held == 0, "mode {mode} at {k}");
                assert_eq!(
                    refused, 0,
                    "mode {mode} at {k}: reads asked of a stopped meter"
                );
                if indexed > 0 && indexed < n {
                    partial += 1;
                    assert_eq!(sent, 0, "mode {mode} at {k}");
                }
            }
            assert!(
                partial >= 3,
                "mode {mode}: {partial} stops inside the index"
            );
        }
    }

    #[test]
    fn an_initial_return_checks_the_bounds_in_full_before_it_derives() {
        // One premise of one body literal makes no check on the meter's cadence, and a sink
        // that grants memory without the full check, as the production sink does, would
        // let the return derive after a stop that was already asked for.
        for mode in MODES {
            let (ix, run, mut st, cid, _, _) = multi_list_return(mode, &[1]);
            let stored = dl(&st).unwrap().store.clauses.len();
            let mut out = Stops::new(&run);
            out.grant = true;
            assert!(rret(&ix, &mut st, cid, &mut out), "mode {mode}");
            assert_eq!(out.polls.get(), 1, "mode {mode}: one full check");
            assert!(
                dl(&st).unwrap().store.clauses.len() > stored,
                "mode {mode}: the return derives"
            );
            let (ix, run, mut st, cid, _, _) = multi_list_return(mode, &[1]);
            let mut out = Stops::new(&run);
            out.grant = true;
            out.refuse = true;
            assert!(rret(&ix, &mut st, cid, &mut out), "mode {mode}");
            assert!(out.polls.get() >= 1 && out.held == 0, "mode {mode}");
            assert!(dl(&st).unwrap().store.interrupted, "mode {mode}");
            assert_eq!(
                dl(&st).unwrap().store.clauses.len(),
                stored,
                "mode {mode}: nothing derived after the stop"
            );
        }
    }

    #[test]
    fn the_meters_of_an_activation_share_one_cadence_through_its_guards() {
        // A check-only meter and a repair's meter read through guarded views of one sink
        // that keeps the activation's count: the check falls on the 1,024th read of the
        // two together, and the repair's charge is a conclusion for every 16 of its own
        // reads, whatever the cadence's phase.
        let run = DlRun::new(false, Default::default());
        let mut out = Stops::new(&run);
        out.cadence = Some(std::cell::Cell::new(0));
        let work = run.work();
        let a = Meter::checks();
        let b = Meter::new(Bill::Repair);
        {
            let g = Guard::new(&mut out);
            for _ in 0..1000 {
                assert!(a.read(1, &g));
            }
        }
        assert_eq!(out.polls.get(), 0);
        {
            let mut g = Guard::new(&mut out);
            for _ in 0..23 {
                assert!(b.read_mut(1, &mut g));
            }
        }
        assert_eq!(out.polls.get(), 0, "1,023 reads make no check");
        {
            let mut g = Guard::new(&mut out);
            assert!(b.read_mut(1, &mut g));
        }
        assert_eq!(out.polls.get(), 1, "the 1,024th read checks");
        assert_eq!(
            run.work() - work,
            1,
            "24 of the repair's reads charged at the check"
        );
        {
            let mut g = Guard::new(&mut out);
            for _ in 0..76 {
                assert!(b.read_mut(1, &mut g));
            }
            b.end(&mut g);
        }
        assert_eq!(
            run.work() - work,
            100 / WORK_READS,
            "the repair's 100 reads"
        );
        assert_eq!(out.cadence.as_ref().unwrap().get(), 76);
        // a wide read is split at each check and carries the rest to the next
        let _ = super::super::dl_rules::meter_probe::take();
        {
            let g = Guard::new(&mut out);
            assert!(a.read(METER_CHECK - 76, &g));
            assert!(a.read(2 * METER_CHECK + 5, &g));
        }
        let (_, checks, most) = super::super::dl_rules::meter_probe::take();
        assert_eq!((out.polls.get(), checks), (4, 3));
        assert_eq!(most, METER_CHECK);
        assert_eq!(out.cadence.as_ref().unwrap().get(), 5);
    }

    #[test]
    fn a_refused_bulk_read_charges_only_the_reads_up_to_its_check() {
        // A fresh meter that charges is asked for a count that crosses two checks and is
        // refused at the first: it charges the check's reads and none of those past it.
        let n = 2 * METER_CHECK + 5;
        let meter = Meter::new(Bill::Work);
        let mut calls = Vec::new();
        let mut poll = |w: usize| {
            calls.push(w);
            false
        };
        assert!(!meter.read_poll(n, &mut poll));
        assert_eq!(calls, [METER_CHECK / WORK_READS], "the diagnostic's poll");
        assert!(
            !meter.end_poll(&mut |_| true),
            "the stopped meter stays stopped"
        );
        let run = DlRun::new(false, Default::default());
        let mut out = Stops::new(&run);
        out.refuse = true;
        let work = run.work();
        let meter = Meter::new(Bill::Work);
        assert!(!meter.read_mut(n, &mut out));
        assert_eq!(out.polls.get(), 1, "one check");
        assert_eq!(
            run.work() - work,
            METER_CHECK / WORK_READS,
            "a sink's charge"
        );
    }

    #[test]
    fn a_return_admits_the_sizes_of_its_lists_before_it_makes_them() {
        // A wide returned body whose first literal has no premise: the buffer of the lists'
        // sizes is admitted before it is made, so that a grant below it refuses the return
        // before the heap grows by it.
        for mode in MODES {
            let n = 1 << 14;
            let (ix, run, st, c) = meter_fixture(mode, n, 0, 1);
            let sizes = n * std::mem::size_of::<usize>();
            let mut out = Stops::new(&run);
            let mut found = Found::default();
            let meter = Meter::checks();
            let (go, heap) = super::super::numeric::tests::measure(|| {
                let mut g = Guard::new(&mut out);
                let go = ret_found(&ix, &st, &c, None, &meter, &mut found, &mut g);
                assert_eq!(g.bytes(), found.held_bytes(), "mode {mode}");
                go
            });
            assert!(go && found.products_len() == 0, "mode {mode}");
            assert_eq!(out.held, 0, "mode {mode}");
            assert!(out.peak >= sizes, "mode {mode}: charged {}", out.peak);
            assert!(
                heap.peak <= out.peak + 4096,
                "mode {mode}: the heap's {} past the charge of {}",
                heap.peak,
                out.peak
            );
            let mut out = Stops::new(&run);
            out.budget = Some(sizes / 2);
            let mut found = Found::default();
            let meter = Meter::checks();
            let (go, heap) = super::super::numeric::tests::measure(|| {
                let mut g = Guard::new(&mut out);
                let go = ret_found(&ix, &st, &c, None, &meter, &mut found, &mut g);
                assert_eq!(g.bytes(), found.held_bytes(), "mode {mode}");
                go
            });
            assert!(!go && found.products_len() == 0, "mode {mode}");
            assert_eq!(out.held, 0, "mode {mode}");
            assert!(
                heap.peak < sizes / 2,
                "mode {mode}: the heap grew {}",
                heap.peak
            );
        }
    }

    #[test]
    fn a_late_replay_keeps_m_return_s_rule_across_its_batches() {
        // The batch that a flush starts carries M-return's rule, so that the derivation
        // trace names it for every product of the replay.
        for mode in MODES {
            let (ix, run, mut st, cid, _, _) = multi_list_return(mode, &[1, 1]);
            let c = run.table.get(cid).clone();
            let mut out = Stops::new(&run);
            let mut guard = Guard::new(&mut out);
            let meter = Meter::checks();
            let mut batch = Found::default();
            batch.rule = "mret";
            assert!(ret_found(
                &ix, &st, &c, None, &meter, &mut batch, &mut guard
            ));
            assert_eq!(batch.product_rules(), ["mret"], "mode {mode}");
            assert!(
                m_flush(&ix, &mut st, &mut batch, &meter, &mut guard),
                "mode {mode}"
            );
            assert_eq!(batch.rule, "mret", "mode {mode}");
            assert!(ret_found(
                &ix, &st, &c, None, &meter, &mut batch, &mut guard
            ));
            assert_eq!(batch.product_rules(), ["mret"], "mode {mode}");
        }
    }

    #[test]
    fn hyper_and_its_partners_check_the_bounds_at_a_fixed_count_of_reads() {
        // Hyper on D(u) with the ontology clause D ∧ A → H and `n` premises of A(u), and the
        // partners of A(u) that Hyper's conjunctions and disjointness sets push
        let prem: Side = (vec![Lit::x(0)], vec![]);
        let hyper = |n: usize, after: Option<usize>| {
            let (ix, run, mut st, _, d, u, _) = wide_index(n);
            let mut out = Stops::new(&run);
            if let Some(k) = after {
                out.refuse = true;
                out.after = k;
            }
            let mut found = Found::default();
            let go = {
                let mut g = Guard::new(&mut out);
                let go = hyper_at(&ix, &mut st, &mut g, d, u, &prem, &mut found, false);
                assert_eq!(g.bytes(), found.held_bytes());
                go
            };
            let refused = super::super::dl_rules::meter_probe::take_refused();
            (go, found.products_len(), out.polls.get(), out.held, refused)
        };
        let partners = |n: usize, after: Option<usize>| {
            let (ix, run, mut st, a, _, u, _) = wide_index(n);
            let mut out = Stops::new(&run);
            if let Some(k) = after {
                out.refuse = true;
                out.after = k;
            }
            let mut found = Found::default();
            let go = {
                let mut g = Guard::new(&mut out);
                let go = push_partners_admitted(
                    &ix, &mut st, &mut g, a, u, None, false, &prem, &mut found,
                );
                assert_eq!(g.bytes(), found.held_bytes());
                go
            };
            let refused = super::super::dl_rules::meter_probe::take_refused();
            (
                go,
                found.one_sides().len(),
                out.polls.get(),
                out.held,
                refused,
            )
        };
        meter_grows(
            "Hyper's premises",
            METER_CHECK,
            [1024, 2048, 4096, 8192],
            |n| {
                let (go, prods, polls, held, _) = hyper(n, None);
                assert!(go && prods == 1 && held == 0, "{n}");
                (3 * n, polls)
            },
        );
        meter_grows(
            "Hyper's partners",
            METER_CHECK,
            [1024, 2048, 4096, 8192],
            |n| {
                let (go, sides, polls, held, _) = partners(n, None);
                assert!(go && sides == n && held == 0, "{n}");
                (2 * n, polls)
            },
        );
        let n = 3 * METER_CHECK;
        let (_, _, granted, _, _) = hyper(n, None);
        for k in 0..granted {
            let (go, prods, _, held, refused) = hyper(n, Some(k));
            assert!(
                !go && prods == 0 && held == 0 && refused == 0,
                "Hyper at {k}"
            );
        }
        let (_, _, granted, _, _) = partners(n, None);
        for k in 0..granted {
            let (go, sides, _, held, refused) = partners(n, Some(k));
            assert!(
                !go && sides < n && held == 0 && refused == 0,
                "partners at {k}"
            );
        }
    }

    #[test]
    fn a_root_fact_s_offer_checks_the_bounds_at_a_fixed_count_of_reads() {
        // A root fact over the constant u with `n` contexts registered for u, and `h` head
        // literals over u
        let offer = |n: usize, h: usize, after: Option<usize>| {
            let mut sig = Sig::new();
            let atoms: Vec<Ex> = (0..h).map(|i| sig.class(&format!("A{i}"))).collect();
            let u = sig.ind("u");
            let (ix, _) = probe_ix(sig);
            let run = DlRun::new(false, Default::default());
            let ls: Vec<Lit> = atoms.iter().map(|&a| glit(&run, &ix, a, u)).collect();
            let fact = Clause::new(vec![], ls);
            let RTerm::C(cu) = c(u, &ix) else {
                unreachable!()
            };
            let mut st = State::default();
            let id = ds(&mut st).store.clauses.len() as u32;
            assert!(ds(&mut st).store.add(fact.clone()).is_some());
            let mut out = Stops::new(&run);
            let r = rst(&mut st, &out);
            r.edges.insert(cu, (0..n as Ex).map(|i| 1000 + i).collect());
            if let Some(k) = after {
                out.refuse = true;
                out.after = k;
            }
            let _ = super::super::dl_rules::meter_probe::take_refused();
            offer(&ix, &mut st, id, &fact, &mut out);
            let refused = super::super::dl_rules::meter_probe::take_refused();
            (
                out.polls.get(),
                out.sent.len(),
                dl(&st).unwrap().store.interrupted,
                out.held,
                refused,
            )
        };
        meter_grows(
            "registrations",
            METER_CHECK,
            [1024, 2048, 4096, 8192],
            |n| {
                let (polls, sent, cut, held, _) = offer(n, 1, None);
                assert!(sent == n && !cut && held == 0, "{n}");
                (n, polls)
            },
        );
        meter_grows("head", METER_CHECK, [1024, 2048, 4096, 8192], |n| {
            let (polls, sent, cut, held, _) = offer(1, n, None);
            assert!(sent == 1 && !cut && held == 0, "{n}");
            (n, polls)
        });
        let (granted, _, _, _, _) = offer(3 * METER_CHECK, 1, None);
        for k in 0..granted {
            let (_, sent, cut, held, refused) = offer(3 * METER_CHECK, 1, Some(k));
            assert!(cut && sent == 0 && held == 0 && refused == 0, "at {k}");
        }
    }

    #[test]
    fn m_return_s_late_replay_admits_its_lists_and_refuses_over_budget() {
        for mode in MODES {
            // 1. 3-literal returned clause A(u) ∧ B(u) ∧ C(u) → H(u) with 4 premises each
            // for B and C; late premise K(x) → A(u) yields a 1 × 4 × 4 product below fold's
            // internal charging thresholds.
            let setup = |counts: &[usize], extra_ret: bool| {
                let mut sig = Sig::new();
                let h = sig.class("H");
                let h2 = sig.class("H2");
                let late_k = sig.class("LateK");
                let atoms: Vec<Ex> = (0..counts.len())
                    .map(|i| sig.class(&format!("A{i}")))
                    .collect();
                let total: usize = counts.iter().sum();
                let ks: Vec<Ex> = (0..total).map(|i| sig.class(&format!("K{i}"))).collect();
                let u = sig.ind("u");
                let (ix, _) = probe_ix(sig);
                let mut run = DlRun::new(false, Default::default());
                run.mrepair = mode;
                let lits: Vec<Lit> = atoms.iter().map(|&a| glit(&run, &ix, a, u)).collect();
                let gh = glit(&run, &ix, h, u);
                let gh2 = glit(&run, &ix, h2, u);
                let mut st = State::default();
                let mut ki = 0usize;
                for (&l, &cnt) in lits.iter().zip(counts) {
                    for _ in 0..cnt {
                        let k = ks[ki];
                        ki += 1;
                        let id = ds(&mut st).store.clauses.len() as u32;
                        assert!(
                            ds(&mut st)
                                .store
                                .add(Clause::new(vec![Lit::x(k)], vec![l]))
                                .is_some()
                        );
                        ds(&mut st).store.by_xl.entry(l).or_default().push(id);
                    }
                }
                let mut ids = vec![run.table.push(Clause::new(lits.clone(), vec![gh]))];
                if extra_ret {
                    ids.push(run.table.push(Clause::new(lits.clone(), vec![gh2])));
                }
                {
                    let out = Stops::new(&run);
                    let (_, mut m) = mtest(&mut st, &out);
                    m.rets.insert(lits[0], ids);
                }
                let premise = Clause::new(vec![Lit::x(late_k)], vec![lits[0]]);
                let prem = side(&premise, lits[0]);
                (ix, run, st, lits[0], prem)
            };

            // The lists of one 1 × 4 × 4 late product, admitted exactly before they are
            // built: the guard holds what the product holds.
            let (ix, run, mut st, la, prem) = setup(&[0, 4, 4], false);
            let c0 = run
                .table
                .get(mrep_get(dl(&st).unwrap(), &Stops::new(&run)).unwrap().rets[&la][0])
                .clone();
            let held_one = {
                let mut probe = Found::default();
                let mut o = Stops::new(&run);
                let mut g = Guard::new(&mut o);
                let meter = Meter::checks();
                assert!(
                    ret_found(&ix, &st, &c0, Some((la, &prem)), &meter, &mut probe, &mut g),
                    "mode {mode}"
                );
                assert_eq!(probe.products_len(), 1, "mode {mode}");
                assert_eq!(g.bytes(), probe.held_bytes(), "mode {mode}");
                probe.held_bytes()
            };
            assert!(held_one > 0, "mode {mode}");

            // 1. A granted late replay admits the lists, derives 16 clauses, charges the
            // product's tables as they grow, and releases everything.
            let stored = dl(&st).unwrap().store.clauses.len();
            let mut out = Stops::new(&run);
            assert!(
                m_late(&ix, &mut st, la, &prem, &Meter::checks(), &mut out),
                "mode {mode}"
            );
            assert_eq!(
                dl(&st).unwrap().store.clauses.len() - stored,
                16,
                "mode {mode}"
            );
            assert!(!dl(&st).unwrap().store.interrupted, "mode {mode}");
            assert_eq!(out.held, 0, "mode {mode}");
            assert!(out.peak > held_one, "mode {mode}: {} {held_one}", out.peak);
            let one_peak = out.peak;

            // 2. A budget below the lists refuses before the drain, derives nothing,
            // interrupts the store and holds nothing.
            let (ix, run, mut st, la, prem) = setup(&[0, 4, 4], false);
            let stored = dl(&st).unwrap().store.clauses.len();
            let mut out = Stops::new(&run);
            out.budget = Some(held_one - 1);
            assert!(
                !m_late(&ix, &mut st, la, &prem, &Meter::checks(), &mut out),
                "mode {mode}"
            );
            assert_eq!(
                dl(&st).unwrap().store.clauses.len(),
                stored,
                "mode {mode}: nothing derived on refusal"
            );
            assert!(dl(&st).unwrap().store.interrupted, "mode {mode}");
            assert_eq!(out.held, 0, "mode {mode}");

            // 3. Two returns in one batch hold both products' lists and one product's
            // tables at a time.
            let (ix, run, mut st, la, prem) = setup(&[0, 4, 4], true);
            let stored = dl(&st).unwrap().store.clauses.len();
            let mut out = Stops::new(&run);
            assert!(
                m_late(&ix, &mut st, la, &prem, &Meter::checks(), &mut out),
                "mode {mode}"
            );
            assert_eq!(
                dl(&st).unwrap().store.clauses.len() - stored,
                32,
                "mode {mode}"
            );
            assert!(
                out.peak > one_peak && out.peak < 2 * one_peak,
                "mode {mode}: {} against one product's {one_peak}",
                out.peak
            );
            assert_eq!(out.held, 0, "mode {mode}");

            // 4. Empty replay (missing partner list): the only reservation is the buffer
            // of the three lists' sizes, admitted before it is made, and the bounds are
            // checked by that admission and before the batch drains.
            let sizes = 3 * std::mem::size_of::<usize>();
            let (ix, run, mut st, la, prem) = setup(&[0, 4, 0], false);
            let mut out = Stops::new(&run);
            assert!(
                m_late(&ix, &mut st, la, &prem, &Meter::checks(), &mut out),
                "mode {mode}"
            );
            assert_eq!(out.asked, sizes, "mode {mode}");
            assert_eq!(out.polls.get(), 2, "mode {mode}");
            assert_eq!(out.held, 0, "mode {mode}");
            let mut out = Stops::new(&run);
            out.refuse = true;
            assert!(
                !m_late(&ix, &mut st, la, &prem, &Meter::checks(), &mut out),
                "mode {mode}"
            );
            assert_eq!(out.asked, sizes, "mode {mode}");
            assert_eq!(out.held, 0, "mode {mode}");
            assert!(dl(&st).unwrap().store.interrupted, "mode {mode}");

            // 5. A late product of 1 × 512^6 × 8 choices stops on its tables' charge within
            // the budget, without an overflow and before it derives anything.
            let (ix, run, mut st, la, prem) = setup(&[0, 512, 512, 512, 512, 512, 512, 8], false);
            let stored = dl(&st).unwrap().store.clauses.len();
            let mut out = Stops::new(&run);
            out.budget = Some(4 << 20);
            assert!(
                !m_late(&ix, &mut st, la, &prem, &Meter::checks(), &mut out),
                "mode {mode}"
            );
            assert!(!out.overflow, "mode {mode}");
            assert!(out.peak < 16 << 20, "mode {mode}: {}", out.peak);
            assert_eq!(out.held, 0, "mode {mode}");
            assert!(dl(&st).unwrap().store.interrupted, "mode {mode}");
            assert_eq!(dl(&st).unwrap().store.clauses.len(), stored, "mode {mode}");

            // 6. Interruption during drain releases the batch's admission. The checks of
            // the preparation, the sizes' buffer and the product's admission, and m_flush's
            // check before the drain are granted, and the next check refuses, which is
            // fold's first charge inside the drain.
            let (ix, run, mut st, la, prem) = setup(&[0, 16, 17], false);
            let c0 = run
                .table
                .get(mrep_get(dl(&st).unwrap(), &Stops::new(&run)).unwrap().rets[&la][0])
                .clone();
            let (prep_polls, prep_asked) = {
                let mut probe = Found::default();
                let mut o = Stops::new(&run);
                {
                    let mut g = Guard::new(&mut o);
                    let meter = Meter::checks();
                    assert!(
                        ret_found(&ix, &st, &c0, Some((la, &prem)), &meter, &mut probe, &mut g),
                        "mode {mode}"
                    );
                    assert_eq!(probe.products_len(), 1, "mode {mode}");
                    drop(probe);
                    g.release_to(0);
                }
                (o.polls.get(), o.asked)
            };
            let granted = prep_polls + 1;
            let stored = dl(&st).unwrap().store.clauses.len();
            let mut out = Stops::new(&run);
            out.refuse = true;
            out.after = granted;
            assert!(
                !m_late(&ix, &mut st, la, &prem, &Meter::checks(), &mut out),
                "mode {mode}"
            );
            assert_eq!(
                out.polls.get(),
                granted + 1,
                "mode {mode}: the refused check follows the flush's"
            );
            assert!(
                out.asked > prep_asked,
                "mode {mode}: the drain asked for memory, {} against {prep_asked}",
                out.asked
            );
            assert_eq!(
                dl(&st).unwrap().store.clauses.len(),
                stored,
                "mode {mode}: the refused charge comes before the first conclusion"
            );
            assert!(dl(&st).unwrap().store.interrupted, "mode {mode}");
            assert_eq!(
                out.held, 0,
                "mode {mode}: interrupted drain must release batch"
            );
        }
    }

    /// A root whose repair state lists 256 constants, each with 256 ground literals that
    /// the context `k` alone holds, for [`m_registered`]'s scratch.
    fn many_held(mode: u8) -> (Index, DlRun, State, Ex, Vec<u32>) {
        let mut sig = Sig::new();
        let k = sig.class("K");
        let atoms: Vec<Ex> = (0..256).map(|i| sig.class(&format!("S{i}"))).collect();
        let inds: Vec<Ex> = (0..256).map(|i| sig.ind(&format!("v{i}"))).collect();
        let (ix, _) = probe_ix(sig);
        let mut run = DlRun::new(false, Default::default());
        run.mrepair = mode;
        let mut st = State::default();
        let mut us = Vec::new();
        {
            let out = Stops::new(&run);
            let (_, mut mh) = mtest(&mut st, &out);
            for &ind in &inds {
                let RTerm::C(cu) = c(ind, &ix) else { panic!() };
                us.push(cu);
                let mut held = Vec::new();
                for &a in &atoms {
                    let l = glit(&run, &ix, a, ind);
                    held.push(l.xid());
                    mh.holders.insert(l, vec![k]);
                    mh.hold_set.insert((k, l));
                }
                mh.held_at.insert(cu, held);
            }
        }
        (ix, run, st, k, us)
    }

    #[test]
    fn the_repair_s_scratch_is_admitted_before_it_is_built() {
        // the replay of a context's registrations admits the pairs it lists before it lists
        // them, so a refusal stops it before the scratch is built, and with every check
        // passed it charges and polls the scan of pairs it sends nothing for
        for mode in MODES {
            let (_ix, run, mut st, k, us) = many_held(mode);
            let mut out = Stops::new(&run);
            out.refuse = true;
            let ((), alloc) =
                super::super::numeric::tests::measure(|| m_registered_t(&mut st, k, &us, &mut out));
            assert!(out.stopped() && out.asked >= 65_536 * 8, "mode {mode}");
            assert!(alloc.peak < 65_536, "mode {mode}: {alloc:?}");
            assert!(
                ds(&mut st).store.interrupted && out.held == 0,
                "mode {mode}"
            );
            let (_ix, run, mut st, k, us) = many_held(mode);
            let mut out = Stops::new(&run);
            let work = run.work();
            m_registered_t(&mut st, k, &us, &mut out);
            assert!(out.sent.is_empty() && out.held == 0, "mode {mode}");
            assert!(out.asked >= 65_536 * 8, "mode {mode}");
            assert!(run.work() - work >= 65_536 / 16 - 1, "mode {mode}");
            assert!(out.polls.get() >= 65_536 / M_SCAN, "mode {mode}");
        }
    }

    #[test]
    fn the_repair_s_scans_without_output_are_charged_and_polled() {
        // a notice whose literal is in the bodies of 50,000 root clauses that the holder
        // holds no other literal of, and a root clause offered to the holders of its body,
        // which share none, each charge their reads and check the run's bounds
        for mode in MODES {
            let mut sig = Sig::new();
            let [a, b, k] = ["A", "B", "K"].map(|n| sig.class(n));
            let u = sig.ind("u");
            let heads: Vec<Ex> = (0..64).map(|i| sig.class(&format!("H{i}"))).collect();
            let (ix, _) = probe_ix(sig);
            let mut run = DlRun::new(false, Default::default());
            run.mrepair = mode;
            let (ga, gb) = (glit(&run, &ix, a, u), glit(&run, &ix, b, u));
            let mut st = State::default();
            let out = Stops::new(&run);
            let (_, mut mh) = mtest(&mut st, &out);
            ds(&mut st).store.add(Clause::new(
                vec![ga, gb],
                vec![glit(&run, &ix, heads[0], u)],
            ));
            let sample = ds(&mut st).store.clauses[0].clone();
            for _ in 1..50_000 {
                ds(&mut st).store.clauses.push(sample.clone());
            }
            mh.gbody.insert(ga, (0..50_000).collect());
            let mut out = Stops::new(&run);
            drop(mh);
            let work = run.work();
            assert!(rmark(&ix, &mut st, k, ga.xid(), &mut out), "mode {mode}");
            let notice = run.work() - work;
            assert!(notice >= 50_000 / 16 - 1, "mode {mode}: {notice}");
            assert!(out.polls.get() >= 50_000 / M_SCAN, "mode {mode}");
            assert_eq!(out.held, 0, "mode {mode}");
            assert!(
                out.asked >= 50_000 * 4,
                "mode {mode}: the returns' ids admitted"
            );
            // two body literals held by 50,000 contexts each, none by both
            let mut mh = mrep_get(dl(&st).unwrap(), &out).unwrap();
            mh.holders.insert(ga, (100..50_100).collect());
            mh.holders.insert(gb, (60_000..110_000).collect());
            drop(mh);
            let c = Clause::new(vec![ga, gb], vec![glit(&run, &ix, heads[1], u)]);
            let mut out = Stops::new(&run);
            let work = run.work();
            m_offer(&ix, &mut st, 1, &c, &mut out);
            assert!(run.work() - work >= 50_000 / 16 - 1, "mode {mode}");
            assert!(out.polls.get() >= 1 && out.sent.is_empty(), "mode {mode}");
            assert_eq!(out.held, 0, "mode {mode}");
            // with one of them held once, the offer reads the shorter list
            let mut mh = mrep_get(dl(&st).unwrap(), &out).unwrap();
            mh.holders.insert(gb, vec![60_000]);
            drop(mh);
            let mut out = Stops::new(&run);
            let work = run.work();
            m_offer(&ix, &mut st, 2, &c, &mut out);
            assert!(run.work() - work <= 1, "mode {mode}: the shorter list");
        }
    }

    #[test]
    fn a_return_body_takes_deferred_unit_notices_and_later_notices() {
        for mode in MODES {
            let mut sig = Sig::new();
            let [a, b] = ["A", "B"].map(|name| sig.class(name));
            let u = sig.ind("u");
            let (ix, root) = probe_ix(sig);
            let mut run = DlRun::new(false, Default::default());
            run.mrepair = mode;
            let [a, b] = [a, b].map(|p| glit(&run, &ix, p, u));
            let mut hub = State::default();
            let mut out = Stops::new(&run);
            let fact = Clause::new(vec![], vec![a]);
            let other_fact = Clause::new(vec![], vec![b]);
            ds(&mut hub).store.add(fact.clone());
            ds(&mut hub).store.add(other_fact.clone());
            m_offer(&ix, &mut hub, 0, &fact, &mut out);
            m_offer(&ix, &mut hub, 1, &other_fact, &mut out);

            let mut early = State::default();
            let mut late = State::default();
            let (early_id, late_id) = (501, 502);
            let work = run.work();
            assert!(m_note(
                &ix,
                root,
                early_id,
                &mut early,
                a,
                &unit(),
                &mut out
            ));
            assert!(m_note(
                &ix,
                root,
                early_id,
                &mut early,
                b,
                &unit(),
                &mut out
            ));
            assert!(m_note(&ix, root, late_id, &mut late, b, &unit(), &mut out));
            assert!(out.sent.is_empty());
            assert_eq!(run.work(), work);

            let ret = Clause::new(vec![a, b], vec![]);
            ds(&mut hub).store.add(ret.clone());
            m_offer(&ix, &mut hub, 2, &ret, &mut out);
            let [(dest, Concl::RRet(cid))] = out.sent.as_slice() else {
                panic!(
                    "expected one return to the early holder, got {:?}",
                    out.sent
                );
            };
            assert_eq!(*dest, early_id);
            let cid = *cid;
            assert_eq!(*out.dl().table.get(cid), ret);
            out.sent.clear();

            assert!(m_note(&ix, root, late_id, &mut late, a, &unit(), &mut out));
            assert_eq!(out.sent, [(root, Concl::RMark(late_id, a.xid()))]);
            out.sent.clear();
            assert!(rmark(&ix, &mut hub, late_id, a.xid(), &mut out));
            assert_eq!(out.sent, [(late_id, Concl::RRet(cid))]);
        }
    }

    #[test]
    fn a_return_body_offered_before_a_unit_keeps_its_notices_open() {
        let mut sig = Sig::new();
        let a = sig.class("A");
        let u = sig.ind("u");
        let (ix, root) = probe_ix(sig);
        let mut run = DlRun::new(false, Default::default());
        run.mrepair = MREPAIR_ON | MREPAIR_CF;
        let a = glit(&run, &ix, a, u);
        let ret = Clause::new(vec![a], vec![]);
        let fact = Clause::new(vec![], vec![a]);
        let mut hub = State::default();
        let mut out = Stops::new(&run);
        ds(&mut hub).store.add(ret.clone());
        ds(&mut hub).store.add(fact.clone());
        m_offer(&ix, &mut hub, 0, &ret, &mut out);
        m_offer(&ix, &mut hub, 1, &fact, &mut out);
        assert!(m_note(
            &ix,
            root,
            501,
            &mut State::default(),
            a,
            &unit(),
            &mut out
        ));
        assert_eq!(out.sent, [(root, Concl::RMark(501, a.xid()))]);
    }

    #[test]
    fn stopped_deferred_replay_releases_its_buffer_and_sends_no_return() {
        let mut sig = Sig::new();
        let a = sig.class("A");
        let u = sig.ind("u");
        let (ix, _) = probe_ix(sig);
        let mut run = DlRun::new(false, Default::default());
        run.mrepair = MREPAIR_ON | MREPAIR_CF;
        let a = glit(&run, &ix, a, u);
        let ret = Clause::new(vec![a], vec![]);
        let fact = Clause::new(vec![], vec![a]);
        let mut hub = State::default();
        let mut out = Stops::new(&run);
        ds(&mut hub).store.add(fact.clone());
        ds(&mut hub).store.add(ret.clone());
        m_offer(&ix, &mut hub, 0, &fact, &mut out);
        let tab = run.mtab.get().unwrap();
        let initial = tab.bytes();
        let count = 2 * super::super::dl_rules::METER_CHECK;
        for h in 0..count as Ex {
            assert_eq!(tab.defer_unit(a, h, &mut out), Some(true));
        }
        let deferred_bytes = tab.bytes() - initial;
        assert!(deferred_bytes >= count * std::mem::size_of::<Ex>());
        let ledger = run.bytes();
        out.refuse = true;
        m_offer(&ix, &mut hub, 1, &ret, &mut out);
        assert!(dl(&hub).unwrap().store.interrupted);
        assert!(out.stopped() && out.polls.get() > 0);
        assert!(out.sent.is_empty());
        let m = mrep_get(dl(&hub).unwrap(), &out).unwrap();
        assert!((1..count).contains(&m.holders[&a].len()));
        assert!(!m.gbody.contains_key(&a));
        drop(m);
        assert_eq!(
            run.bytes() + deferred_bytes,
            ledger + (tab.bytes() - initial)
        );
    }

    #[test]
    fn demand_wins_against_three_unstepped_writers_during_admission() {
        use std::sync::Barrier;

        struct Writer<'a> {
            run: &'a DlRun,
            admissions: &'a Barrier,
            detached: &'a Barrier,
            reserved: usize,
        }
        impl Sink for Writer<'_> {
            fn send(&mut self, _: Ex, _: Concl) {}
            fn me(&mut self, _: Concl) {}
            fn dl(&self) -> &DlRun {
                self.run
            }
            fn admit_dl(&mut self, bytes: usize) -> bool {
                assert!(bytes > 0);
                self.reserved += bytes;
                self.admissions.wait();
                self.detached.wait();
                true
            }
            fn commit_dl(&mut self, reserved: usize, retained: usize) {
                assert_eq!(retained, 0, "the demand detached the vector");
                self.reserved -= reserved;
            }
        }

        let mut sig = Sig::new();
        let a = sig.class("A");
        let u = sig.ind("u");
        let (ix, _) = probe_ix(sig);
        let mut run = DlRun::new(false, Default::default());
        run.mrepair = MREPAIR_ON | MREPAIR_CF;
        let a = glit(&run, &ix, a, u);
        let ret = Clause::new(vec![a], vec![]);
        let fact = Clause::new(vec![], vec![a]);
        let mut hub = State::default();
        let mut root_sink = Stops::new(&run);
        ds(&mut hub).store.add(fact.clone());
        ds(&mut hub).store.add(ret.clone());
        m_offer(&ix, &mut hub, 0, &fact, &mut root_sink);
        let admissions = Barrier::new(4);
        let detached = Barrier::new(4);
        let run = &run;
        std::thread::scope(|scope| {
            for holder in [501, 502, 503] {
                let mut writer = Writer {
                    run,
                    admissions: &admissions,
                    detached: &detached,
                    reserved: 0,
                };
                scope.spawn(move || {
                    let tab = run.mtab.get().unwrap();
                    assert_eq!(tab.defer_unit(a, holder, &mut writer), Some(false));
                    assert_eq!(writer.reserved, 0);
                });
            }
            admissions.wait();
            m_offer(&ix, &mut hub, 1, &ret, &mut root_sink);
            detached.wait();
        });
        assert!(root_sink.sent.is_empty());
        for holder in [501, 502, 503] {
            assert!(rmark(&ix, &mut hub, holder, a.xid(), &mut root_sink));
        }
        assert_eq!(root_sink.sent.len(), 3);
        assert!(
            root_sink
                .sent
                .iter()
                .all(|&(_, c)| matches!(c, Concl::RRet(_)))
        );
    }

    #[test]
    fn a_root_unit_is_found_by_its_literal_while_it_lives() {
        // the root's units are indexed by literal as the root processes them, so the test
        // reads no list of the root's facts, and a unit that died is no unit
        for mode in MODES {
            let mut sig = Sig::new();
            let [a, b, cc] = ["A", "B", "C"].map(|n| sig.class(n));
            let u = sig.ind("u");
            let (ix, _) = probe_ix(sig);
            let mut run = DlRun::new(false, Default::default());
            run.mrepair = mode;
            let (ga, gb) = (glit(&run, &ix, a, u), glit(&run, &ix, b, u));
            let gc = glit(&run, &ix, cc, u);
            let RTerm::C(cu) = c(u, &ix) else { panic!() };
            let mut st = State::default();
            let mut out = Stops::new(&run);
            rst(&mut st, &out);
            mrep_new(ds(&mut st), &out);
            let unit = Clause::new(vec![], vec![ga]);
            let two = Clause::new(vec![], vec![gb, gc]);
            ds(&mut st).store.add(unit.clone());
            ds(&mut st).store.add(two.clone());
            m_offer(&ix, &mut st, 0, &unit, &mut out);
            m_offer(&ix, &mut st, 1, &two, &mut out);
            // facts the index does not list are not read
            ds(&mut st)
                .root
                .as_deref_mut()
                .unwrap()
                .ready
                .insert(cu, vec![0, 1]);
            assert!(root_unit_t(dl(&st).unwrap(), &out, ga), "mode {mode}");
            assert!(!root_unit_t(dl(&st).unwrap(), &out, gb), "mode {mode}");
            ds(&mut st).store.clauses[0].set_dead_for_test(true);
            assert!(!root_unit_t(dl(&st).unwrap(), &out, ga), "mode {mode}");
            let mut fresh = State::default();
            rst(&mut fresh, &out);
            mrep_new(ds(&mut fresh), &out);
            ds(&mut fresh).store.add(unit.clone());
            ds(&mut fresh)
                .root
                .as_deref_mut()
                .unwrap()
                .ready
                .insert(cu, vec![0]);
            assert!(
                !root_unit_t(dl(&fresh).unwrap(), &out, ga),
                "mode {mode}: not indexed"
            );
        }
    }

    #[test]
    fn a_reach_charges_the_state_it_makes() {
        // the first reach of a context that has no state for Tier D makes it, and the run's
        // memory takes all of it
        for mode in MODES {
            let mut sig = Sig::new();
            let k = sig.class("K");
            let (ix, _) = probe_ix(sig);
            let mut run = DlRun::new(false, Default::default());
            run.mrepair = mode;
            let mut out = Stops::new(&run);
            let mut st = State::default();
            let (before, held) = (run.bytes(), st.bytes());
            assert!(rreach(&ix, k, &mut st, TOP, &mut out), "mode {mode}");
            let (charged, made) = (run.bytes() - before, st.bytes() - held);
            assert!(
                charged >= made,
                "mode {mode}: charged {charged}, made {made}"
            );
        }
    }

    #[test]
    fn a_reach_replays_registrations_once_and_tells_a_successor_once() {
        // the registrations that wait for a context's reach go with it, and a reached
        // context tells each successor of its reach once, however often it meets it
        for mode in MODES {
            let mut sig = Sig::new();
            let k = sig.class("K");
            let (ix, root) = probe_ix(sig);
            let mut run = DlRun::new(false, Default::default());
            run.mrepair = mode;
            let mut out = Stops::new(&run);
            let mut st = State::default();
            register(&mut st, k, vec![0], &mut out);
            rreach(&ix, root, &mut st, k, &mut out);
            register(&mut st, k, vec![1], &mut out);
            let m = mrep_get(dl(&st).unwrap(), &out).unwrap();
            assert!(m.regs.get(&k).is_none_or(|v| v.is_empty()), "mode {mode}");
            let mut st = State::default();
            rreach(&ix, k, &mut st, TOP, &mut out);
            out.sent.clear();
            new_succ(&mut st, 77, &mut out);
            new_succ(&mut st, 77, &mut out);
            let n = out
                .sent
                .iter()
                .filter(|(_, c)| matches!(c, Concl::RReach(_)))
                .count();
            assert_eq!(n, 1, "mode {mode}");
        }
    }

    #[test]
    fn the_deficits_hold_promoted_facts_and_take_cf_only_with_the_repair() {
        // a product that derive sent the root as a fact is held, and the diagnostic reads
        // M-return-cf's premises only where M-return ran with them
        let mut sig = Sig::new();
        let [b, k] = ["B", "K"].map(|n| sig.class(n));
        let u = sig.ind("u");
        let (ix, _) = probe_ix(sig);
        let run = DlRun::new(false, Default::default());
        let gb = glit(&run, &ix, b, u);
        let mut st = State::default();
        st.subs.insert(k);
        ds(&mut st).empty_core = true;
        let mut out = Stops::new(&run);
        super::super::dl_rules::derive(&ix, &mut st, (vec![], vec![gb]), &mut out);
        assert!(dl(&st).unwrap().promoted.contains(&[gb][..]));
        let lists = [vec![(vec![Lit::x(k)], vec![])]];
        let held = products_held(
            &ix,
            &st,
            &lists,
            &[gb],
            &run.lits,
            &mut Reads::new(&mut |_| true),
        );
        assert_eq!(held, Some(true));
        assert!(!marker_def_cf(MREPAIR_CF) && !marker_def_cf(0));
        assert!(marker_def_cf(MREPAIR_ON | MREPAIR_CF) && !marker_def_cf(MREPAIR_ON));
    }

    #[test]
    fn the_deficits_charge_and_poll_their_products() {
        // 256 premises on each of two literals give 65,536 products, all tautologies, which
        // the copy charges and polls as it goes, and a refusal of a poll ends it
        let mut sig = Sig::new();
        let [a, b, k, z] = ["A", "B", "K", "Z"].map(|n| sig.class(n));
        let u = sig.ind("u");
        let hs: Vec<Ex> = (0..512).map(|i| sig.class(&format!("H{i}"))).collect();
        let (ix, _) = probe_ix(sig);
        let run = DlRun::new(false, Default::default());
        let (ga, gb) = (glit(&run, &ix, a, u), glit(&run, &ix, b, u));
        let mut st = State::default();
        for &h in &hs[..256] {
            ds(&mut st)
                .store
                .add(Clause::new(vec![Lit::x(k)], vec![ga, Lit::x(z), Lit::x(h)]));
        }
        for &h in &hs[256..] {
            ds(&mut st)
                .store
                .add(Clause::new(vec![Lit::x(z)], vec![gb, Lit::x(k), Lit::x(h)]));
        }
        let inv = inv_of(&ix, dix(&ix));
        let order = Rooted {
            ix: &ix,
            lits: &run.lits,
            inv: &inv,
            ground_total: true,
            total_named: false,
        };
        let mut max = Vec::new();
        while ds(&mut st)
            .store
            .next(&ix, Some(&order), &mut max)
            .is_some()
        {}
        let m = MarkerCtx {
            me: k,
            held: vec![ga, gb],
            succ: vec![],
            edges: vec![],
            units: vec![],
        };
        let rg = [Clause::new(vec![ga, gb], vec![])];
        let (mut polls, mut work) = (0, 0);
        let def = marker_def(&ix, &m, &st, &rg, &run.lits, false, &mut |n| {
            polls += 1;
            work += n;
            true
        });
        let def = def.unwrap().unwrap();
        assert_eq!((def.owed, def.unchecked), (0, 0));
        assert!(
            polls >= 65_536 / METER_CHECK && work >= 65_536,
            "{polls} {work}"
        );
        let cut = marker_def(&ix, &m, &st, &rg, &run.lits, false, &mut |_| false);
        assert!(cut.is_err());
    }

    /// Reports the failures that a test over [`MODES`] collected, so that one run shows
    /// every mode's.
    fn report(fails: &[String]) {
        assert!(fails.is_empty(), "{}", fails.join("\n"));
    }

    #[test]
    fn the_repair_s_scratch_stays_within_its_admission() {
        // the destinations of a notice, the returns of a notice and the holders of an
        // offered clause, 40,000 of each and all passing, are built in the bytes admitted
        // for them: what the handler allocates at its most is the admission and the state
        // it charged
        const N: u32 = 40_000;
        let mut fails = Vec::new();
        for mode in MODES {
            let mut sig = Sig::new();
            let [a, b, k, hd] = ["A", "B", "K", "H"].map(|n| sig.class(n));
            let u = sig.ind("u");
            let (ix, _) = probe_ix(sig);
            let mut run = DlRun::new(false, Default::default());
            run.mrepair = mode;
            let (ga, gb) = (glit(&run, &ix, a, u), glit(&run, &ix, b, u));
            let gh = glit(&run, &ix, hd, u);
            let RTerm::C(cu) = c(u, &ix) else { panic!() };
            let many: Vec<Ex> = (100_000..100_000 + N).collect();
            let within = |fails: &mut Vec<String>, what: &str, peak, out: &Stops, grown| {
                if peak > out.peak + grown + 4096 {
                    fails.push(format!(
                        "mode {mode} {what}: allocated {peak}, admitted {} and charged {grown}",
                        out.peak
                    ));
                }
            };
            // the destinations of the notice of ga, each sent the marker already
            let mut st = State::default();
            let mut out = Stops::new(&run);
            let (r, mut mh) = mtest(&mut st, &out);
            r.edges.insert(cu, many.clone());
            for &d in &many {
                mh.reach_set.insert(d);
                r.ground_sent_early.insert((d, ga.xid()));
            }
            drop(mh);
            let before = run.bytes();
            let (_, alloc) = super::super::numeric::tests::measure(|| {
                rmark(&ix, &mut st, k, ga.xid(), &mut out)
            });
            within(
                &mut fails,
                "destinations",
                alloc.peak,
                &out,
                run.bytes() - before,
            );
            // the returns of the notice of ga: N root clauses ga → H whose ids it sent
            let mut st = State::default();
            let mut out = Stops::new(&run);
            out.sent.reserve(N as usize + 16);
            let (_, mut mh) = mtest(&mut st, &out);
            mh.gbody.insert(ga, (0..N).collect());
            let mut one = Clause::new(vec![ga], vec![gh]);
            ds(&mut st).store.add(one.clone());
            ds(&mut st).store.clauses[0].sent = Some(0);
            let sample = ds(&mut st).store.clauses[0].clone();
            for _ in 1..N {
                ds(&mut st).store.clauses.push(sample.clone());
            }
            drop(mh);
            let before = run.bytes();
            let (_, alloc) = super::super::numeric::tests::measure(|| {
                rmark(&ix, &mut st, k, ga.xid(), &mut out)
            });
            within(
                &mut fails,
                "returns",
                alloc.peak,
                &out,
                run.bytes() - before,
            );
            if out.sent.len() != N as usize {
                fails.push(format!("mode {mode} returns: {} sent", out.sent.len()));
            }
            // the holders of ga and gb, N contexts that hold both, for the offer of ga ∧ gb
            let mut st = State::default();
            let mut out = Stops::new(&run);
            out.sent.reserve(N as usize + 16);
            let (_, mut mh) = mtest(&mut st, &out);
            mh.holders.insert(ga, many.clone());
            mh.holders.insert(gb, many.clone());
            for &h in &many {
                mh.hold_set.insert((h, ga));
                mh.hold_set.insert((h, gb));
            }
            one = Clause::new(vec![ga, gb], vec![gh]);
            ds(&mut st).store.add(one.clone());
            ds(&mut st).store.clauses[0].sent = Some(0);
            drop(mh);
            let before = run.bytes();
            let (_, alloc) =
                super::super::numeric::tests::measure(|| m_offer(&ix, &mut st, 0, &one, &mut out));
            within(
                &mut fails,
                "holders",
                alloc.peak,
                &out,
                run.bytes() - before,
            );
            if out.sent.len() != N as usize {
                fails.push(format!("mode {mode} holders: {} sent", out.sent.len()));
            }
        }
        report(&fails);
    }

    #[test]
    fn the_destination_scan_is_charged_and_polled() {
        // a notice over a constant that 200,000 contexts the root does not reach registered
        // for sends nothing, charges its reads, checks the run's bounds as it goes, and
        // stops at a refusal after its admission
        const N: u32 = 200_000;
        let mut fails = Vec::new();
        for mode in MODES {
            let mut sig = Sig::new();
            let [a, k] = ["A", "K"].map(|n| sig.class(n));
            let u = sig.ind("u");
            let (ix, _) = probe_ix(sig);
            let mut run = DlRun::new(false, Default::default());
            run.mrepair = mode;
            let ga = glit(&run, &ix, a, u);
            let RTerm::C(cu) = c(u, &ix) else { panic!() };
            for after in [usize::MAX, 1] {
                let mut st = State::default();
                let mut out = Stops::new(&run);
                let (r, mh) = mtest(&mut st, &out);
                r.edges.insert(cu, (100_000..100_000 + N).collect());
                drop(mh);
                out.refuse = true;
                out.after = after;
                let work = run.work();
                rmark(&ix, &mut st, k, ga.xid(), &mut out);
                let (work, polls) = (run.work() - work, out.polls.get());
                let cut = ds(&mut st).store.interrupted;
                if !out.sent.is_empty() || out.held != 0 {
                    fails.push(format!("mode {mode} after {after}: sent or held"));
                }
                if after == 1 {
                    if !cut || polls != 2 {
                        fails.push(format!(
                            "mode {mode}: a refusal after the admission, interrupted {cut}, {polls} checks"
                        ));
                    }
                } else if cut || work < N as usize / WORK_READS - 1 || polls < N as usize / M_SCAN {
                    fails.push(format!(
                        "mode {mode}: {work} work and {polls} checks for {N} reads"
                    ));
                }
            }
        }
        report(&fails);
    }

    #[test]
    fn the_body_checks_are_charged_per_literal() {
        // 256 root clauses with the same 2,048 ground body literals, of which the holder
        // holds all but the last in the body's order, and an offer of the clause to 256
        // such holders: each check of a body literal counts as a read
        const B: usize = 2048;
        const H: u32 = 256;
        let reads = H as usize * (B - 1);
        let mut fails = Vec::new();
        for mode in MODES {
            let mut sig = Sig::new();
            let [k, hd] = ["K", "H"].map(|n| sig.class(n));
            let ss: Vec<Ex> = (0..B).map(|i| sig.class(&format!("S{i}"))).collect();
            let u = sig.ind("u");
            let (ix, _) = probe_ix(sig);
            let mut run = DlRun::new(false, Default::default());
            run.mrepair = mode;
            let body: Vec<Lit> = ss.iter().map(|&s| glit(&run, &ix, s, u)).collect();
            let one = Clause::new(body, vec![glit(&run, &ix, hd, u)]);
            let (&l, &last) = (one.body().first().unwrap(), one.body().last().unwrap());
            // the notice of the body's first literal
            let mut st = State::default();
            let mut out = Stops::new(&run);
            let (_, mut mh) = mtest(&mut st, &out);
            mh.gbody.insert(l, (0..H).collect());
            for &m in &one.body()[1..B - 1] {
                mh.hold_set.insert((k, m));
            }
            for _ in 0..H {
                ds(&mut st).store.add(one.clone());
            }
            let sample = ds(&mut st).store.clauses[0].clone();
            ds(&mut st).store.clauses.resize(H as usize, sample);
            drop(mh);
            let work = run.work();
            rmark(&ix, &mut st, k, l.xid(), &mut out);
            let (work, polls) = (run.work() - work, out.polls.get());
            if !out.sent.is_empty() || work < reads / WORK_READS - 1 || polls < reads / M_SCAN {
                fails.push(format!(
                    "mode {mode} notice: {work} work, {polls} checks, {} sent",
                    out.sent.len()
                ));
            }
            // the offer to 256 holders of every body literal but the last
            let mut st = State::default();
            let mut out = Stops::new(&run);
            let (_, mut mh) = mtest(&mut st, &out);
            let hs: Vec<Ex> = (100_000..100_000 + H).collect();
            for &m in one.body() {
                mh.holders.insert(m, hs.clone());
                if m != last {
                    for &h in &hs {
                        mh.hold_set.insert((h, m));
                    }
                }
            }
            ds(&mut st).store.add(one.clone());
            drop(mh);
            let work = run.work();
            m_offer(&ix, &mut st, 0, &one, &mut out);
            let (work, polls) = (run.work() - work, out.polls.get());
            if !out.sent.is_empty() || work < reads / WORK_READS - 1 || polls < reads / M_SCAN {
                fails.push(format!(
                    "mode {mode} offer: {work} work, {polls} checks, {} sent",
                    out.sent.len()
                ));
            }
        }
        report(&fails);
    }

    #[test]
    fn the_deficit_count_polls_within_a_context() {
        // one holder of 4,096 ground literals over a constant that 256 contexts the root
        // reaches registered for, none of which holds a marker: the count charges the
        // 1,048,576 pairs it checks and polls among them, and a refusal of the first poll
        // inside the holder ends it
        const L: usize = 4096;
        const D: u32 = 256;
        let mut sig = Sig::new();
        let k = sig.class("K");
        let ss: Vec<Ex> = (0..L).map(|i| sig.class(&format!("S{i}"))).collect();
        let u = sig.ind("u");
        let (ix, root) = probe_ix(sig);
        let run = DlRun::new(false, Default::default());
        let RTerm::C(cu) = c(u, &ix) else { panic!() };
        let dests: Vec<Ex> = (100_000..100_000 + D).collect();
        let ctx = |me: Ex| MarkerCtx {
            me,
            held: vec![],
            succ: vec![],
            edges: vec![],
            units: vec![],
        };
        let mut cs = vec![MarkerCtx {
            succ: dests.iter().copied().chain([k]).collect(),
            edges: vec![(cu, dests.clone())],
            ..ctx(root)
        }];
        cs.extend(dests.iter().map(|&d| ctx(d)));
        cs.push(MarkerCtx {
            held: ss.iter().map(|&s| glit(&run, &ix, s, u)).collect(),
            ..ctx(k)
        });
        let def = || MarkerDef {
            bottom: false,
            marks: vec![],
            owed: 0,
            unchecked: 0,
        };
        let defs: Vec<Option<MarkerDef>> = cs.iter().map(|_| Some(def())).collect();
        let (mut polls, mut work) = (0, 0);
        let n = marker_deficits(&ix, &cs, &defs, &run.lits, &mut |w| {
            polls += 1;
            work += w;
            true
        });
        let pairs = L * D as usize;
        assert_eq!(n, Some([pairs, 0, 0]));
        assert!(
            work >= pairs / WORK_READS && polls >= pairs / METER_CHECK,
            "{work} work, {polls} checks"
        );
        // a check per context passes, and the first one inside the holder refuses
        let mut calls = 0;
        let n = marker_deficits(&ix, &cs, &defs, &run.lits, &mut |_| {
            calls += 1;
            calls <= cs.len()
        });
        assert_eq!((n, calls), (None, cs.len() + 1));
    }

    /// A context K holding a(u) and b(u), with `na` premises K → a(u) ∨ Z ∨ H_i and `nb`
    /// premises Z → b(u) ∨ K ∨ H_j, whose products with the root clause a(u) ∧ b(u) → ⊥ are
    /// all tautologies, and `dead` further premises on a(u) that died, for the diagnostic.
    fn def_ctx(na: usize, nb: usize, dead: usize) -> (Index, DlRun, State, MarkerCtx, Clause) {
        let mut sig = Sig::new();
        let [a, b, k, z] = ["A", "B", "K", "Z"].map(|n| sig.class(n));
        let u = sig.ind("u");
        let hs: Vec<Ex> = (0..na + nb + dead)
            .map(|i| sig.class(&format!("H{i}")))
            .collect();
        let (ix, _) = probe_ix(sig);
        let run = DlRun::new(false, Default::default());
        let (ga, gb) = (glit(&run, &ix, a, u), glit(&run, &ix, b, u));
        let mut st = State::default();
        for &h in &hs[..na] {
            ds(&mut st)
                .store
                .add(Clause::new(vec![Lit::x(k)], vec![ga, Lit::x(z), Lit::x(h)]));
        }
        for &h in &hs[na..na + nb] {
            ds(&mut st)
                .store
                .add(Clause::new(vec![Lit::x(z)], vec![gb, Lit::x(k), Lit::x(h)]));
        }
        for &h in &hs[na + nb..] {
            ds(&mut st)
                .store
                .add(Clause::new(vec![Lit::x(k)], vec![ga, Lit::x(h)]));
        }
        let inv = inv_of(&ix, dix(&ix));
        let order = Rooted {
            ix: &ix,
            lits: &run.lits,
            inv: &inv,
            ground_total: true,
            total_named: false,
        };
        let mut max = Vec::new();
        while ds(&mut st)
            .store
            .next(&ix, Some(&order), &mut max)
            .is_some()
        {}
        let n = ds(&mut st).store.clauses.len();
        for s in &mut ds(&mut st).store.clauses[n - dead..] {
            s.set_dead_for_test(true);
        }
        let m = MarkerCtx {
            me: k,
            held: vec![ga, gb],
            succ: vec![],
            edges: vec![],
            units: vec![],
        };
        (ix, run, st, m, Clause::new(vec![ga, gb], vec![]))
    }

    #[test]
    fn the_diagnostic_charges_what_it_reads_where_it_reads_it() {
        // 63 x 65 tautological products, short of a multiple of the poll, charge every
        // choice; 8,192 dead premises charge their reads though no list keeps them; a
        // holder of 100,000 literals is read under the run's checks
        let (ix, run, st, m, rg) = def_ctx(63, 65, 0);
        let mut work = 0;
        let def = marker_def(&ix, &m, &st, &[rg], &run.lits, false, &mut |n| {
            work += n;
            true
        });
        assert_eq!(
            def.map(|d| d.map(|d| (d.owed, d.unchecked))),
            Ok(Some((0, 0)))
        );
        assert!(work >= 63 * 65, "{work} work for {} products", 63 * 65);
        // the dead premises are read twice, as stored clauses and as candidates
        let read = |dead| {
            let (ix, run, st, m, rg) = def_ctx(1, 1, dead);
            let mut work = 0;
            let def = marker_def(&ix, &m, &st, &[rg], &run.lits, false, &mut |n| {
                work += n;
                true
            });
            assert!(def.is_ok_and(|d| d.is_some()));
            work
        };
        let (none, dead) = (read(0), read(8192));
        assert!(
            dead - none >= 2 * 8192 / WORK_READS - 16,
            "{} work for 8,192 dead premises",
            dead - none
        );
        let (ix, run, st, mut m, rg) = def_ctx(1, 1, 0);
        m.held.extend((0..100_000).map(Lit::xl));
        let mut polls = 0;
        let def = marker_def(&ix, &m, &st, &[rg], &run.lits, false, &mut |_| {
            polls += 1;
            true
        });
        assert!(def.is_ok_and(|d| d.is_some()));
        assert!(
            polls >= 100_000 / METER_CHECK,
            "{polls} checks for 100,000 held literals"
        );
    }

    #[test]
    fn a_refusal_at_any_check_of_the_diagnostic_ends_it() {
        // for each check k of a complete count, a run whose check k refuses gets no count
        let (ix, run, st, m, rg) = def_ctx(16, 16, 64);
        let rg = [rg];
        let mut total = 0;
        assert!(
            marker_def(&ix, &m, &st, &rg, &run.lits, false, &mut |_| {
                total += 1;
                true
            })
            .is_ok_and(|d| d.is_some())
        );
        for k in 1..=total {
            let mut calls = 0;
            let def = marker_def(&ix, &m, &st, &rg, &run.lits, false, &mut |_| {
                calls += 1;
                calls < k
            });
            assert!(def.is_err(), "marker_def, check {k} of {total}");
        }
        // the count over a holder of 64 literals and 64 destinations
        let mut sig = Sig::new();
        let k = sig.class("K");
        let ss: Vec<Ex> = (0..64).map(|i| sig.class(&format!("S{i}"))).collect();
        let u = sig.ind("u");
        let (ix, root) = probe_ix(sig);
        let run = DlRun::new(false, Default::default());
        let RTerm::C(cu) = c(u, &ix) else { panic!() };
        let dests: Vec<Ex> = (100_000..100_064).collect();
        let ctx = |me: Ex| MarkerCtx {
            me,
            held: vec![],
            succ: vec![],
            edges: vec![],
            units: vec![],
        };
        let mut cs = vec![MarkerCtx {
            succ: dests.iter().copied().chain([k]).collect(),
            edges: vec![(cu, dests.clone())],
            ..ctx(root)
        }];
        cs.extend(dests.iter().map(|&d| ctx(d)));
        cs.push(MarkerCtx {
            held: ss.iter().map(|&s| glit(&run, &ix, s, u)).collect(),
            ..ctx(k)
        });
        let defs: Vec<Option<MarkerDef>> = cs
            .iter()
            .map(|_| {
                Some(MarkerDef {
                    bottom: false,
                    marks: vec![],
                    owed: 0,
                    unchecked: 0,
                })
            })
            .collect();
        let mut total = 0;
        assert_eq!(
            marker_deficits(&ix, &cs, &defs, &run.lits, &mut |_| {
                total += 1;
                true
            }),
            Some([64 * 64, 0, 0])
        );
        for k in 1..=total {
            let mut calls = 0;
            let n = marker_deficits(&ix, &cs, &defs, &run.lits, &mut |_| {
                calls += 1;
                calls < k
            });
            assert_eq!(n, None, "marker_deficits, check {k} of {total}");
        }
    }

    #[test]
    fn a_replay_over_many_constants_checks_the_bounds() {
        // a registration replay for 200,000 constants that hold no literal reads each, so a
        // stopped run's check ends it before any admission
        for mode in MODES {
            let (_ix, run, mut st, k, _) = many_held(mode);
            let new: Vec<u32> = (1_000_000..1_200_000).collect();
            let mut out = Stops::new(&run);
            let work = run.work();
            m_registered_t(&mut st, k, &new, &mut out);
            assert!(
                out.polls.get() >= 200_000 / M_SCAN,
                "mode {mode}: {}",
                out.polls.get()
            );
            assert!(run.work() - work >= 200_000 / WORK_READS - 1, "mode {mode}");
            let (_ix, run, mut st, k, _) = many_held(mode);
            let mut out = Stops::new(&run);
            out.refuse = true;
            m_registered_t(&mut st, k, &new, &mut out);
            assert!(out.asked == 0 && out.held == 0, "mode {mode}");
            assert!(ds(&mut st).store.interrupted, "mode {mode}");
        }
    }

    #[test]
    fn the_deficit_count_reads_each_successor_and_copy() {
        // a root's 50,000 successor entries, and 50,000 copies to total, are read one by one
        // under the run's checks
        let sig = Sig::new();
        let (ix, root) = probe_ix(sig);
        let run = DlRun::new(false, Default::default());
        let none = |me: Ex, succ: Vec<Ex>| MarkerCtx {
            me,
            held: vec![],
            succ,
            edges: vec![],
            units: vec![],
        };
        let def = || {
            Some(MarkerDef {
                bottom: false,
                marks: vec![],
                owed: 1,
                unchecked: 0,
            })
        };
        for (succ, copies) in [(50_000, 1), (0, 50_000)] {
            // one successor listed 50,000 times, which the reach meets once
            let cs = [none(root, std::iter::repeat_n(100_000, succ).collect())];
            let defs: Vec<Option<MarkerDef>> = (0..copies).map(|_| def()).collect();
            let mut polls = 0;
            let n = marker_deficits(&ix, &cs, &defs, &run.lits, &mut |_| {
                polls += 1;
                true
            });
            assert_eq!(n, Some([0, copies as usize, 0]));
            assert!(
                polls >= 50_000 / METER_CHECK,
                "{polls} checks for {succ} successors and {copies} copies"
            );
        }
    }

    /// A small signature: classes, individuals and roles by name.
    pub(in crate::classify) struct Sig {
        it: Interner,
        ax: Axioms,
        dl: DlAx,
    }

    impl Sig {
        pub(in crate::classify) fn new() -> Sig {
            Sig {
                it: Interner::new(),
                ax: Axioms::default(),
                dl: DlAx::default(),
            }
        }
        pub(in crate::classify) fn class(&mut self, n: &str) -> Ex {
            self.it.class(&Class::new(format!("urn:t:{n}")))
        }
        pub(in crate::classify) fn ind(&mut self, n: &str) -> Ex {
            self.it.nominal(&NamedIndividual::new(format!("urn:t:{n}")))
        }
        pub(in crate::classify) fn role(&mut self, n: &str) -> Role {
            self.it
                .role(RoleName::Object(ObjectProperty::new(format!("urn:t:{n}"))))
        }
        pub(in crate::classify) fn role_with_inv(&mut self, n: &str) -> (Role, Role) {
            let p = ObjectProperty::new(format!("urn:t:{n}"));
            let r = self.it.role(RoleName::Object(p.clone()));
            let ri = self.it.role(RoleName::Inverse(p));
            (r, ri)
        }
        fn some(&mut self, r: Role, c: Ex) -> Ex {
            self.it.node(Node::Exist(r, c))
        }
        /// An existential restriction with its hypothetical successor, as normalization
        /// gives every existential restriction of a run.
        pub(in crate::classify) fn some_h(&mut self, r: Role, c: Ex) -> Ex {
            let e = self.some(r, c);
            let h = self.it.fresh_class();
            self.dl.hyp.insert(e, h);
            e
        }
        /// Gives a seeded existential a positive occurrence without adding a consequence.
        pub(in crate::classify) fn positive_some_h(&mut self, r: Role, c: Ex) -> Ex {
            let e = self.some_h(r, c);
            self.sub(e, e);
            e
        }
        pub(in crate::classify) fn clause(&mut self, body: Vec<Ex>, head: Vec<Ex>) {
            self.dl.clauses.push((body, head));
        }
        pub(in crate::classify) fn at_most(&mut self, guard: Ex, n: u32, r: Role, filler: Ex) {
            self.dl.counting = true;
            self.dl.atmost.push((guard, n, r, filler));
        }
        pub(in crate::classify) fn self_loop(&mut self, r: Role) -> Ex {
            let d = self.it.node(Node::SelfLoop(r));
            self.sub(d, d);
            d
        }
        pub(in crate::classify) fn self_count(&mut self, r: Role, filler: Ex) -> Ex {
            let d = self.self_loop(r);
            let q = self.it.node(Node::Conj(d.min(filler), d.max(filler)));
            self.sub(q, q);
            self.dl.self_counts.push((r, filler, q));
            self.dl.counting = true;
            q
        }
        pub(in crate::classify) fn conjunction(&mut self, a: Ex, b: Ex) -> Ex {
            self.it.conj(a, b)
        }
        pub(in crate::classify) fn all(&mut self, r: Role, c: Ex) -> Ex {
            self.it.node(Node::Forall(r, c))
        }
        pub(in crate::classify) fn disjoint_classes(&mut self, classes: Vec<Ex>) {
            self.ax.disjoint.push(classes);
        }
        pub(in crate::classify) fn disjoint_roles(&mut self, a: Role, b: Role) {
            self.dl
                .rdis
                .push(crate::classify::index::role_disjoint_pair(a, b));
        }
        pub(in crate::classify) fn role_sub(&mut self, sub: Role, sup: Role) {
            self.ax.role_subs.push((sub, sup));
        }
        fn sub(&mut self, a: Ex, b: Ex) {
            self.ax.subs.push((a, b));
        }
    }

    /// The state after a saturation of one context, the root unless the test names
    /// another, as `root` here.
    struct Done {
        ix: Index,
        ctx: Contexts,
        root: Ex,
        run: DlRun,
    }

    impl Done {
        /// Adds a given premise only after the earlier ones have been processed.
        fn add_last(&self, body: &[XLit], head: &[XLit]) {
            self.add_last_at(self.root, body, head);
        }

        fn add_last_at(&self, at: Ex, body: &[XLit], head: &[XLit]) {
            let inv = inv_of(&self.ix, dix(&self.ix));
            let l = |&v: &XLit| match self.run.lits.lit(v, inv) {
                Made::Lit(l) => l,
                _ => panic!("a literal"),
            };
            {
                let mut st = self.ctx[at as usize].get().unwrap().st.lock();
                let clause =
                    Clause::new(body.iter().map(l).collect(), head.iter().map(l).collect());
                assert!(ds(&mut st).store.add(clause).is_some());
            }
            self.resaturate(at);
        }

        fn add_unit(&self, at: Ex, unit: Ex) {
            self.ctx[at as usize]
                .get()
                .unwrap()
                .todo
                .lock()
                .push(Concl::Sub(unit));
            self.resaturate(at);
        }

        fn resaturate(&self, at: Ex) {
            saturate(
                &self.ix,
                &self.ctx,
                &[at],
                &[at],
                &[],
                &test_bounds(&self.run),
            )
            .unwrap();
        }

        fn bottom(&self) -> bool {
            self.ctx[self.root as usize].get().unwrap().st.lock().bottom
        }
        /// The root's live clauses, each as its body and head in general form.
        fn clauses(&self) -> Vec<(Vec<XLit>, Vec<XLit>)> {
            self.clauses_of(self.root)
        }
        /// The live clauses of the context of `at`.
        fn clauses_of(&self, at: Ex) -> Vec<(Vec<XLit>, Vec<XLit>)> {
            let dx = dix(&self.ix);
            let inv = inv_of(&self.ix, dx);
            let Some(c) = self.ctx[at as usize].get() else {
                return Vec::new();
            };
            let st = c.st.lock();
            let Some(d) = dl(&st) else { return Vec::new() };
            d.store
                .live_clauses()
                .map(|s| {
                    let v = |ls: &[Lit]| ls.iter().map(|&l| self.run.lits.view(l, inv)).collect();
                    (v(s.c.body()), v(s.c.head()))
                })
                .collect()
        }
        /// Whether the root holds the clause with an empty body and this head, or one that
        /// subsumes it.
        fn has(&self, head: &[XLit]) -> bool {
            self.clauses()
                .iter()
                .any(|(b, h)| b.is_empty() && h.iter().all(|l| head.contains(l)))
        }
        /// Whether the context holds the unit `a(x)`.
        fn subs(&self, a: Ex) -> bool {
            self.ctx[self.root as usize]
                .get()
                .unwrap()
                .st
                .lock()
                .subs
                .contains(&a)
        }
    }

    /// Normalize the ontology and run the rooted scheduler so that a proof
    /// probe can read the surviving clauses of each actual holder.
    fn proof_saturation(source: &str) -> (Done, Interner) {
        use super::super::{dl_norm, index};
        let doc = crate::ofn_read::parse(source).unwrap();
        let axioms: Vec<_> = doc.axioms.iter().map(|a| &a.kind).collect();
        let mut it = Interner::new();
        let mut ax = Axioms::default();
        for a in &axioms {
            index::normalize(a, &mut it, &mut ax);
        }
        let allowed = dl_norm::Allowed {
            rooted: true,
            ..Default::default()
        };
        let (_, dl_ax) = dl_norm::normalize(&axioms, &mut it, &mut ax, None, &|| false, allowed)
            .unwrap()
            .unwrap();
        let root = dl_ax.root.unwrap();
        ax.dl = Some(Box::new(dl_ax));
        let ix = Index::build(&ax, &mut it, None, &|| false).unwrap();
        let mut roots = ax.classes;
        roots.extend([TOP, root]);
        roots.extend(ax.individuals);
        roots.extend(&ix.nominals);
        roots.sort_unstable();
        roots.dedup();
        let mut run = DlRun::new(false, Default::default());
        run.mrepair = marker_repair(true);
        let ctx = (0..it.nodes.len()).map(|_| OnceLock::new()).collect();
        saturate(&ix, &ctx, &roots, &[], &[], &test_bounds(&run)).unwrap();
        (Done { ix, ctx, root, run }, it)
    }

    #[test]
    fn rooted_witness_returns_the_mixed_choice_with_its_grounded_filler() {
        for (source, existential) in [
            (
                include_str!("../../tests/fixtures/dl1220/fragment.ofn"),
                false,
            ),
            (
                include_str!("../../tests/fixtures/dl1220/fragment-exist.ofn"),
                true,
            ),
        ] {
            let (d, mut it) = proof_saturation(source);
            let [h, p, k] =
                ["H", "P", "K"].map(|s| it.class(&Class::new(format!("urn:fragment:{s}"))));
            let [u, v] = ["u", "v"].map(|s| {
                c(
                    it.nominal(&NamedIndividual::new(format!("urn:fragment:{s}"))),
                    &d.ix,
                )
            });
            let RTerm::C(base) = u else { unreachable!() };
            let r = it.role(RoleName::Object(ObjectProperty::new("urn:fragment:r")));
            let e = it.node(Node::Exist(r, h));
            let f = RTerm::Fc(e, base);
            let ground = XLit::Atom(k, v);
            let choice = if existential {
                let s = it.role(RoleName::Object(ObjectProperty::new("urn:fragment:s")));
                it.node(Node::Exist(s, p))
            } else {
                p
            };
            let local = XLit::Atom(choice, RTerm::X);
            let outside = d.clauses_of(dix(&d.ix).hyp[&e]);
            assert!(outside.iter().any(|(body, head)| body.as_slice()
                == [XLit::Atom(h, RTerm::X)]
                && head.len() == 2
                && head.contains(&local)
                && head.contains(&ground)));
            assert!(d.has(&[XLit::Atom(h, f)]));
            let image = XLit::Atom(choice, f);
            assert!(d.has(&[image, ground]));
            assert!(!d.has(&[image]) && !d.has(&[ground]));
        }
    }

    #[test]
    fn a_productive_stage_cannot_fix_all_ground_predicates_along_two_witness_edges() {
        let (d, mut it) = proof_saturation(include_str!("../../tests/fixtures/dl1220/nested.ofn"));
        let [h, z, p, b, q] =
            ["H", "Z", "P", "B", "Q"].map(|s| it.class(&Class::new(format!("urn:nested:{s}"))));
        let [r, t] = ["r", "t"].map(|s| {
            it.role(RoleName::Object(ObjectProperty::new(format!(
                "urn:nested:{s}"
            ))))
        });
        let first = it.node(Node::Exist(r, h));
        let second = it.node(Node::Exist(t, z));
        let RTerm::C(u) = c(it.nominal(&NamedIndividual::new("urn:nested:u")), &d.ix) else {
            unreachable!()
        };
        let f = RTerm::Fc(first, u);
        assert!(d.has(&[XLit::Atom(h, f)]));
        let hyp = &dix(&d.ix).hyp;
        let hs = d.clauses_of(hyp[&first]);
        for consequence in [
            XLit::Atom(second, RTerm::X),
            XLit::Atom(z, RTerm::Fx(second)),
        ] {
            assert!(
                hs.iter()
                    .any(|(body, head)| body.as_slice() == [XLit::Atom(h, RTerm::X)]
                        && head.as_slice() == [consequence])
            );
        }
        let zs = d.clauses_of(hyp[&second]);
        assert!(zs.iter().any(|(body, head)| {
            body.as_slice() == [XLit::Atom(z, RTerm::X)]
                && head.len() == 2
                && [b, p]
                    .iter()
                    .all(|&a| head.contains(&XLit::Atom(a, RTerm::X)))
        }));
        let mut stage = d.clauses();
        stage.extend(d.clauses_of(q));
        for (body, head) in stage {
            if body.is_empty() {
                assert_eq!(head.len(), 1);
                assert!(matches!(head[0], XLit::Atom(..) | XLit::Role(..)));
                assert!(!head.contains(&XLit::Atom(second, f)));
                assert!(!matches!(head[0], XLit::Atom(a, _) if a == p || a == b));
            }
        }
    }

    #[test]
    fn a_completed_rooted_stage_can_lack_strictly_dominating_producers() {
        let (d, mut it) = proof_saturation(include_str!("../../tests/fixtures/dl1220/witness.ofn"));
        let [a, h, q] = ["A", "H", "Q"].map(|s| it.class(&Class::new(format!("urn:witness:{s}"))));
        let [base, b, c] = ["a", "b", "c"].map(|s| {
            c(
                it.nominal(&NamedIndividual::new(format!("urn:witness:{s}"))),
                &d.ix,
            )
        });
        let RTerm::C(u) = base else { unreachable!() };
        let r = it.role(RoleName::Object(ObjectProperty::new("urn:witness:r")));
        let f = RTerm::Fc(it.node(Node::Exist(r, h)), u);
        let atom = XLit::Atom(a, base);
        let inv = inv_of(&d.ix, dix(&d.ix));
        let order = Rooted {
            ix: &d.ix,
            lits: &d.run.lits,
            inv: &inv,
            ground_total: true,
            total_named: false,
        };
        let fork = [atom, XLit::Eq(b, f).canon(inv), XLit::Eq(c, f).canon(inv)];
        let mut stage = d.clauses();
        stage.extend(d.clauses_of(q));
        stage.retain(|(body, _)| body.is_empty());
        assert!(
            stage
                .iter()
                .any(|(_, h)| h.len() == 3 && fork.iter().all(|l| h.contains(l)))
        );
        for (_, head) in stage {
            if head.contains(&atom) {
                assert!(head.iter().any(|&l| l != atom && !order.gt(atom, l)));
            }
            for &lit in &head {
                if let XLit::Eq(..) = lit {
                    // No first step on a constant. Every first step on F is
                    // paired with the ground atom, which it cannot dominate.
                    assert!(fork[1..].contains(&lit) && head.contains(&atom));
                    assert!(!order.gt(lit, atom));
                }
            }
        }
    }

    #[test]
    fn a_forced_witness_identification_reverses_the_order_of_a_live_head() {
        let (d, mut it) =
            proof_saturation(include_str!("../../tests/fixtures/dl1220/shared-order.ofn"));
        let [h, p, z] = ["H", "P", "Z"].map(|s| it.class(&Class::new(format!("urn:order:{s}"))));
        let [base, u] = ["a", "u"].map(|s| {
            c(
                it.nominal(&NamedIndividual::new(format!("urn:order:{s}"))),
                &d.ix,
            )
        });
        let [t, r] = ["t", "r"].map(|s| {
            it.role(RoleName::Object(ObjectProperty::new(format!(
                "urn:order:{s}"
            ))))
        });
        let e = it.node(Node::Exist(r, z));
        let witness = it.node(Node::Exist(t, h));
        let RTerm::C(a) = base else { unreachable!() };
        let inv = inv_of(&d.ix, dix(&d.ix));
        assert!(d.has(&[XLit::Eq(RTerm::Fc(witness, a), u).canon(inv)]));
        let local = dix(&d.ix).hyp[&witness];
        for (holder, at, body, greater, smaller) in [
            (local, RTerm::X, vec![XLit::Atom(h, RTerm::X)], e, p),
            (d.root, u, Vec::new(), p, e),
        ] {
            let greater = XLit::Atom(greater, at);
            let smaller = XLit::Atom(smaller, at);
            let state = d.ctx[holder as usize].get().unwrap().st.lock();
            let store = &dl(&state).unwrap().store;
            let as_lit = |v| d.run.lits.get(v, inv).expect("an indexed literal");
            let clause = Clause::new(
                body.into_iter().map(as_lit).collect(),
                vec![as_lit(greater), as_lit(smaller)],
            );
            let id = store
                .clauses
                .iter()
                .enumerate()
                .position(|(i, s)| s.done && !store.is_dead(i) && s.c == clause)
                .expect("the local choice and its ground spelling are both stored");
            assert_eq!(store.maxima(id as u32), &[as_lit(greater)]);
        }
    }

    #[test]
    fn a_query_can_denote_a_name_in_a_productive_stage_without_an_equality_premise() {
        let (d, mut it) =
            proof_saturation(include_str!("../../tests/fixtures/dl1220/query-term.ofn"));
        let q = it.class(&Class::new("urn:query:Q"));
        let nominal = it.nominal(&NamedIndividual::new("urn:query:u"));
        let u = c(nominal, &d.ix);
        // Ground x at u. On the free individual-term algebra there are no
        // rewrite rules. The two non-builtin true atoms have unit producers.
        let truths = [XLit::Atom(q, u), XLit::Atom(nominal, u)];
        for atom in truths {
            assert!(d.has(&[atom]));
        }
        assert!(
            d.clauses()
                .iter()
                .filter(|(b, _)| b.is_empty())
                .all(|(_, h)| h.iter().any(|l| truths.contains(l)))
        );
        let heads: Vec<_> = d
            .clauses_of(q)
            .into_iter()
            .filter(|(b, _)| b.is_empty())
            .collect();
        assert!(!heads.is_empty());
        for (_, head) in heads {
            assert!(head.contains(&XLit::Atom(nominal, RTerm::X)));
            assert!(!head.contains(&XLit::Eq(RTerm::X, u)));
        }
        let state = d.ctx[q as usize].get().unwrap().st.lock();
        assert!(!state.bottom && state.subs.iter().all(|&a| a == TOP || a == q));
    }

    fn test_bounds(run: &DlRun) -> Bounds<'_> {
        Bounds {
            threads: 1,
            deadline: None,
            max_memory: None,
            cancelled: None,
            charge: None,
            base_memory: 0,
            base_queued: 0,
            peak_memory: 0,
            paid_memory: 0,
            dynamic: None,
            dl: Some(run),
            partial: false,
            steps: false,
        }
    }

    /// In `before`, the root, which [`saturate_after`] makes.
    const ROOT: Ex = Ex::MAX;

    fn saturate_root(s: Sig) -> Done {
        saturate_at(s, None)
    }

    /// Saturates the context of `at`, or of the root.
    fn saturate_at(s: Sig, at: Option<Ex>) -> Done {
        saturate_seeded(s, at, |_, _| Vec::new())
    }

    /// Saturates as [`saturate_at`] does, with the root's store holding the clauses of
    /// `seed`, as body and head in general form, in place of its start.
    fn saturate_seeded(
        s: Sig,
        at: Option<Ex>,
        seed: impl FnOnce(&Index, &mut Interner) -> Vec<(Vec<XLit>, Vec<XLit>)>,
    ) -> Done {
        saturate_after(s, &[], at, seed)
    }

    /// Saturates as [`saturate_seeded`] does, after saturating the contexts of `before`
    /// one at a time.
    fn saturate_after(
        s: Sig,
        before: &[Ex],
        at: Option<Ex>,
        seed: impl FnOnce(&Index, &mut Interner) -> Vec<(Vec<XLit>, Vec<XLit>)>,
    ) -> Done {
        saturate_after_with_run(s, before, at, DlRun::new(false, Default::default()), seed)
    }

    fn saturate_after_with_run(
        mut s: Sig,
        before: &[Ex],
        at: Option<Ex>,
        run: DlRun,
        seed: impl FnOnce(&Index, &mut Interner) -> Vec<(Vec<XLit>, Vec<XLit>)>,
    ) -> Done {
        let root = s.it.fresh_class();
        s.dl.root = Some(root);
        for set in &mut s.ax.disjoint {
            set.sort_unstable();
        }
        s.ax.dl = Some(Box::new(std::mem::take(&mut s.dl)));
        let mut ix = Index::build(&s.ax, &mut s.it, None, &|| false).unwrap();
        // the counting dispatch tables, which the classifier builds once a table is long
        // (items 1520 and 1535)
        if let Some(dx) = ix.dl.as_mut()
            && dx.needs_counting_rules()
        {
            let budget =
                super::super::numeric::Budget::new(&super::super::Limits::default(), 0, None);
            dx.build_counting_rules(&ix.roles, &budget).unwrap();
        }
        let ix = ix;
        let ctx: Contexts = (0..s.it.nodes.len()).map(|_| OnceLock::new()).collect();
        let bounds = test_bounds(&run);
        let seeds = seed(&ix, &mut s.it);
        if !seeds.is_empty() {
            let dx = dix(&ix);
            let inv = inv_of(&ix, dx);
            let l = |v: &XLit| match run.lits.lit(*v, inv) {
                Made::Lit(l) => l,
                _ => panic!("a literal"),
            };
            // the seeds go to the first context saturated
            let to = match before.first().copied() {
                Some(ROOT) | None => root,
                Some(e) => e,
            };
            let c = ctx[to as usize].get_or_init(Box::default);
            let mut st = c.st.lock();
            st.init = true;
            let x = ds(&mut st);
            if to == root {
                x.root.get_or_insert_with(Box::default);
            }
            for (b, h) in &seeds {
                x.store.add(Clause::new(
                    b.iter().map(l).collect(),
                    h.iter().map(l).collect(),
                ));
            }
        }
        let root_ex = root;
        let root = at.unwrap_or(root);
        for &e in before {
            let e = if e == ROOT { root_ex } else { e };
            saturate(&ix, &ctx, &[e], &[], &[], &bounds).unwrap();
        }
        saturate(&ix, &ctx, &[root], &[], &[], &bounds).unwrap();
        Done { ix, ctx, root, run }
    }

    pub(in crate::classify) fn c(u: Ex, ix: &Index) -> RTerm {
        match ix.head(u).node {
            Node::Nominal(k) => RTerm::C(k),
            _ => panic!("not a nominal"),
        }
    }

    /// Both event orders for the scalar checker's ordered-conjunction witness. The
    /// points and their unfolded disjuncts are below the inert data head in the literal
    /// order. Their already interned conjunction can join the maximum at its own rank.
    pub(in crate::classify) fn scalar_prefix_delivers_residual(denial: &[u32]) {
        for lazy in [true, false] {
            for max_first in [true, false] {
                let mut sig = Sig::new();
                let [p, q, m, d] = [0, 1, 2, 3].map(|id| sig.it.node(Node::DtAtom(id)));
                let j = sig.it.conj(p, q);
                let at = sig.class("Context");
                let values = [p, q, m];
                let full = super::super::dl_norm::conj_in(
                    &mut sig.it,
                    denial.iter().map(|&i| values[i as usize]).collect(),
                );
                assert_eq!(sig.it.nodes[full as usize], Node::Conj(m, j));
                if lazy {
                    sig.dl.theory = Some(super::super::dl_data::Theory::test_points(
                        &sig.it.nodes,
                        [p, q],
                        Some(m),
                    ));
                } else {
                    sig.sub(full, BOTTOM);
                }

                let done = saturate_at(sig, Some(at));
                let x = |a| XLit::Atom(a, RTerm::X);
                let max = [x(m)];
                let side = [x(j), x(d)];
                let (first, last): (&[_], &[_]) = if max_first {
                    (&max, &side)
                } else {
                    (&side, &max)
                };
                done.add_last(&[], first);
                assert!(!done.subs(d));
                done.add_last(&[], last);
                assert!(done.subs(d) && !done.bottom(), "maximum first: {max_first}");
            }
        }
    }

    /// Item 1220's repair R1 in Pred from a successor over `f_e(u)`: two selected clauses
    /// `H(u) → A(f_e(u)) ∨ Z(x)` and `H(u) → B(f_e(u)) ∨ Z(x)` are the premises of the
    /// successor's `A(x) ∧ B(x) → Z(y)` only when selected partners count, with no fixed
    /// premise and with either one fixed. The clauses cannot go to a predecessor, since
    /// their heads hold an atom over x and one over `f_e(u)`.
    #[test]
    fn root_pred_takes_selected_partners_under_r1() {
        use super::super::dl_clause::Rooted;
        let mut sig = Sig::new();
        let a = sig.class("A");
        let b = sig.class("B");
        let h = sig.class("H");
        let z = sig.class("Z");
        let v = sig.ind("v");
        let r = sig.role("r");
        let e = sig.some_h(r, a);
        let done = saturate_root(sig);
        let ix = &done.ix;
        let lits = &done.run.lits;
        let inv = inv_of(ix, dix(ix));
        let RTerm::C(u) = c(v, ix) else {
            unreachable!()
        };
        let literal = |x| match lits.lit(x, inv) {
            Made::Lit(l) => l,
            _ => panic!("literal"),
        };
        let hyp = literal(XLit::Atom(h, RTerm::C(u)));
        let fa = literal(XLit::Atom(a, RTerm::Fc(e, u)));
        let fb = literal(XLit::Atom(b, RTerm::Fc(e, u)));
        let answer = literal(XLit::Atom(z, RTerm::C(u)));
        let mut st = State::default();
        let o = Rooted {
            ix,
            lits,
            inv: &inv,
            ground_total: true,
            total_named: false,
        };
        for l in [fa, fb] {
            ds(&mut st)
                .store
                .add(Clause::new(vec![hyp], vec![l, Lit::x(z)]));
        }
        let mut maxima = Vec::new();
        while let Some(i) = ds(&mut st).store.next(ix, Some(&o), &mut maxima) {
            let s = &mut ds(&mut st).store.clauses[i as usize];
            s.sel = super::super::dl_rules::selected_always(lits, inv, &s.c);
        }
        assert!(ds(&mut st).store.clauses.iter().all(|s| s.sel));
        let succ = Clause::new(vec![Lit::x(a), Lit::x(b)], vec![answer]);
        let fixed = side(&ds(&mut st).store.clauses[0].c, fa);
        for (sel, want) in [(false, 0), (true, 1)] {
            let mut found = Found::default();
            root_pred_of(ix, &st, e, u, &succ, None, &mut found, lits, sel);
            assert_eq!(found.products_len(), want, "no fixed premise, sel {sel}");
            let mut found = Found::default();
            root_pred_of(
                ix,
                &st,
                e,
                u,
                &succ,
                Some((fa, &fixed)),
                &mut found,
                lits,
                sel,
            );
            assert_eq!(found.products_len(), want, "fixed premise, sel {sel}");
        }
        ds(&mut st)
            .store
            .add(Clause::new(Vec::new(), vec![answer]))
            .unwrap();
        let mut found = Found::default();
        root_pred_of(ix, &st, e, u, &succ, None, &mut found, lits, true);
        assert_eq!(found.products_len(), 0);
    }

    #[test]
    fn a_ground_holder_needs_a_plain_condition_and_a_live_marker_to_be_deferred() {
        use super::super::dl_clause::Rooted;
        let mut sig = Sig::new();
        let g = sig.class("G");
        let h = sig.class("H");
        let individual = sig.ind("u");
        let role = sig.role("r");
        let e = sig.some_h(role, h);
        let (ix, _) = probe_ix(sig);
        let mut run = DlRun::new(false, Default::default());
        run.mrepair = MREPAIR_ON;
        let inv = inv_of(&ix, dix(&ix));
        let RTerm::C(u) = c(individual, &ix) else {
            unreachable!()
        };
        let lit = |view| match run.lits.lit(view, inv) {
            Made::Lit(l) => l,
            _ => panic!("expected a literal"),
        };
        let guard = lit(XLit::Atom(g, RTerm::C(u)));
        let plain = lit(XLit::Atom(h, RTerm::C(u)));
        let successor = lit(XLit::Atom(h, RTerm::Fc(e, u)));
        let mut out = Probe {
            run: &run,
            sent: Vec::new(),
            mine: Vec::new(),
        };
        let mut st = State::default();
        assert!(hyp_l(&mut st, guard.xid(), &mut out));
        let order = Rooted {
            ix: &ix,
            lits: &run.lits,
            inv: &inv,
            ground_total: true,
            total_named: false,
        };
        let mut max = Vec::new();
        assert!(
            ds(&mut st)
                .store
                .next(&ix, Some(&order), &mut max)
                .is_some()
        );
        assert_eq!(
            defer_ground_holder(&ix, &st, &out, guard, &[plain]),
            Some(true)
        );
        assert_eq!(
            defer_ground_holder(&ix, &st, &out, guard, &[successor]),
            Some(false),
            "Join cannot discharge a successor-term condition"
        );

        ds(&mut st).store.add(Clause::new(vec![guard], vec![]));
        assert_eq!(
            defer_ground_holder(&ix, &st, &out, guard, &[plain]),
            Some(false),
            "a denial has subsumed the marker"
        );
    }

    /// Item 1250 Layer 1: split partner policies between Ground Hyper (`!s.gbody`) and Fc
    /// Pred (`include_selected || !s.sel`), plus `gbody` gating on `hyper_at`,
    /// `hyper_roles`, `on_role`, and `join_head`/`join_body` when `sel = false, gbody = true`.
    #[test]
    fn gbody_and_sel_partner_policies_differ() {
        use super::super::dl_clause::Rooted;
        let mut sig = Sig::new();
        let a = sig.class("A");
        let b = sig.class("B");
        let h = sig.class("H");
        let k = sig.class("K");
        let z = sig.class("Z");
        let t_cls = sig.class("T");
        let v = sig.ind("v");
        let w = sig.ind("w");
        let r = sig.role("r");
        let e = sig.some_h(r, a);
        let all_r_t = sig.all(r, t_cls);
        sig.sub(a, t_cls);
        let (ix, _) = probe_ix(sig);
        let run = DlRun::new(false, Default::default());
        let lits = &run.lits;
        let inv = inv_of(&ix, dix(&ix));
        let RTerm::C(u) = c(v, &ix) else {
            unreachable!()
        };
        let RTerm::C(u2) = c(w, &ix) else {
            unreachable!()
        };
        let literal = |x| match lits.lit(x, inv) {
            Made::Lit(l) => l,
            _ => panic!("literal"),
        };
        let hyp = literal(XLit::Atom(h, RTerm::C(u)));
        let fa = literal(XLit::Atom(a, RTerm::Fc(e, u)));
        let fb = literal(XLit::Atom(b, RTerm::Fc(e, u)));
        let ga = literal(XLit::Atom(a, RTerm::C(u)));
        let gb = literal(XLit::Atom(b, RTerm::C(u)));
        let answer = literal(XLit::Atom(z, RTerm::C(u)));
        let r_uv = literal(XLit::Role(r, RTerm::C(u), RTerm::C(u2)));
        let r_ux = literal(XLit::Role(r, RTerm::C(u), RTerm::X));
        let all_u = literal(XLit::Atom(all_r_t, RTerm::C(u)));

        let mut st = State::default();
        let o = Rooted {
            ix: &ix,
            lits,
            inv: &inv,
            ground_total: true,
            total_named: false,
        };
        // Two Fc-headed clauses with ground bodies: sel = false, gbody = true.
        for l in [fa, fb] {
            ds(&mut st)
                .store
                .add(Clause::new(vec![hyp], vec![l, Lit::x(z)]));
        }
        // A ground-bodied clause with maximal A(u) and a ground-bodied role clause r(u, u2).
        ds(&mut st)
            .store
            .add(Clause::new(vec![hyp, Lit::x(k)], vec![ga]));
        ds(&mut st)
            .store
            .add(Clause::new(vec![hyp, Lit::x(k)], vec![r_uv]));
        ds(&mut st)
            .store
            .add(Clause::new(vec![hyp, Lit::x(k)], vec![r_ux]));
        ds(&mut st)
            .store
            .add(Clause::new(vec![hyp, Lit::x(k)], vec![all_u]));
        // A body-side Join target: B(u) -> Z(x), and two live, mutually incomparable
        // producers of B(u): K(x) -> B(u) (gbody=false) and H(u) -> B(u) (gbody=true).
        ds(&mut st)
            .store
            .add(Clause::new(vec![gb], vec![Lit::x(z)]));
        let prod_clean_id = {
            ds(&mut st)
                .store
                .add(Clause::new(vec![Lit::x(k)], vec![gb]));
            ds(&mut st).store.clauses.len() - 1
        };
        let prod_gbody_id = {
            ds(&mut st).store.add(Clause::new(vec![hyp], vec![gb]));
            ds(&mut st).store.clauses.len() - 1
        };

        let mut out = Probe {
            run: &run,
            sent: Vec::new(),
            mine: Vec::new(),
        };
        let mut maxima = Vec::new();
        while let Some(i) = ds(&mut st).store.next(&ix, Some(&o), &mut maxima) {
            index_consts(&ix, ds(&mut st), &maxima, i, &mut out);
            let s = &mut ds(&mut st).store.clauses[i as usize];
            let has_gbody = super::super::dl_rules::selected_always(lits, inv, &s.c);
            s.sel = false;
            s.gbody = has_gbody;
        }
        let store = &dl(&st).unwrap().store;
        let clauses = &store.clauses;
        let prod_clean = &clauses[prod_clean_id];
        let prod_gbody = &clauses[prod_gbody_id];
        assert!(
            prod_clean.done
                && !store.is_dead(prod_clean_id)
                && !prod_clean.gbody
                && !prod_clean.sel
        );
        assert!(
            prod_gbody.done && !store.is_dead(prod_gbody_id) && prod_gbody.gbody && !prod_gbody.sel
        );

        // 1. Fc Pred with sel=false, gbody=true, include_selected=false STILL takes both
        //    partners: no fixed premise, first fixed, and second fixed.
        let succ = Clause::new(vec![Lit::x(a), Lit::x(b)], vec![answer]);
        let fixed_a = side(&ds(&mut st).store.clauses[0].c, fa);
        let fixed_b = side(&ds(&mut st).store.clauses[1].c, fb);
        let mut found = Found::default();
        root_pred_of(&ix, &st, e, u, &succ, None, &mut found, lits, false);
        assert_eq!(
            found.products_len(),
            1,
            "Fc Pred must keep gbody-only partners with no fixed premise"
        );
        for (lit, fixed) in [(fa, &fixed_a), (fb, &fixed_b)] {
            let mut found = Found::default();
            root_pred_of(
                &ix,
                &st,
                e,
                u,
                &succ,
                Some((lit, fixed)),
                &mut found,
                lits,
                false,
            );
            assert_eq!(
                found.products_len(),
                1,
                "Fc Pred must keep gbody-only partners with either fixed premise"
            );
        }

        // 2. Ground Hyper partners in the EXACT same flag state (sel=false, gbody=true)
        //    must exclude the gbody-cut clause.
        let mut ga_count = 0usize;
        for_each_partner_at(&ix, &st, &out, &Meter::checks(), a, u, |_, _, _, _| {
            ga_count += 1;
            true
        });
        assert_eq!(
            ga_count, 0,
            "ground Hyper partners must exclude gbody=true clauses even when sel=false"
        );
        let mut gb_count = 0usize;
        for_each_partner_at(&ix, &st, &out, &Meter::checks(), b, u, |_, _, _, _| {
            gb_count += 1;
            true
        });
        assert_eq!(
            gb_count, 1,
            "ground Hyper partners must still accept empty-body (gbody=false) clauses"
        );

        // 3. hyper_at with gbody=true skips told_of (A ⊑ T) and skips C-filler universals,
        //    while still firing local X-filler universals.
        let prem_a: Side = (vec![hyp, Lit::x(k)], vec![]);
        let mut found = Found::default();
        let mut guard = Guard::new(&mut out);
        assert!(hyper_at(
            &ix, &mut st, &mut guard, a, u, &prem_a, &mut found, true
        ));
        assert!(
            found.one_sides().is_empty(),
            "hyper_at(gbody=true) must skip told_of A(u)->T(u)"
        );
        let mut found = Found::default();
        assert!(hyper_at(
            &ix, &mut st, &mut guard, all_r_t, u, &prem_a, &mut found, true
        ));
        let t_x = literal(XLit::Atom(t_cls, RTerm::X));
        let t_u2 = literal(XLit::Atom(t_cls, RTerm::C(u2)));
        let sides = found.one_sides();
        assert!(
            sides.iter().any(|s| s.1.contains(&t_x)),
            "hyper_roles(gbody=true) must still fire local X-filler universal"
        );
        assert!(
            !sides.iter().any(|s| s.1.contains(&t_u2)),
            "hyper_roles(gbody=true) must skip C-filler universal"
        );

        // 4. on_role with gbody=true skips C-filler but keeps local X-filler.
        let mut found = Found::default();
        assert!(on_role(
            &ix,
            &st,
            &mut guard,
            r,
            u,
            RTerm::C(u2),
            &prem_a,
            &mut found,
            true,
        ));
        assert!(
            found.one_sides().is_empty(),
            "on_role(gbody=true) must skip C-filler"
        );
        let mut found = Found::default();
        assert!(on_role(
            &ix,
            &st,
            &mut guard,
            r,
            u,
            RTerm::X,
            &prem_a,
            &mut found,
            true
        ));
        assert!(
            found.one_sides().iter().any(|s| s.1.contains(&t_x)),
            "on_role(gbody=true) must still fire local X-filler"
        );

        // 5. Join: gbody=true is blocked on head side (join_head & join_body) while still
        //    discharged on body side against a gbody=false producer.
        let head_gbody = Clause::new(vec![hyp, Lit::x(k)], vec![gb]);
        let mut found = Found::default();
        assert!(join_head(
            &ix,
            &st,
            &head_gbody,
            gb,
            &side(&head_gbody, gb),
            &mut found,
            &mut guard,
            true,
        ));
        assert!(
            found.one_sides().is_empty(),
            "join_head(gbody=true) must block gbody head premise"
        );
        let mut found = Found::default();
        assert!(join_head(
            &ix,
            &st,
            &head_gbody,
            gb,
            &side(&head_gbody, gb),
            &mut found,
            &mut guard,
            false,
        ));
        let mut want_head_body = vec![hyp, Lit::x(k)];
        want_head_body.sort();
        assert_eq!(
            found.one_sides(),
            &[(want_head_body, vec![Lit::x(z)])],
            "join_head(gbody=false) must resolve head premise against body target"
        );

        let body_target = Clause::new(vec![gb], vec![Lit::x(z)]);
        let mut found = Found::default();
        assert!(join_body(&ix, &st, &body_target, &mut found, &mut guard));
        assert_eq!(
            found.one_sides(),
            &[(vec![Lit::x(k)], vec![Lit::x(z)])],
            "join_body must resolve only against the live gbody=false producer, excluding the live gbody=true producer"
        );
        // Clearing gbody on the second live producer makes its distinct resolvent appear.
        ds(&mut st).store.clauses[prod_gbody_id].gbody = false;
        let mut found = Found::default();
        assert!(join_body(&ix, &st, &body_target, &mut found, &mut guard));
        assert_eq!(
            found.one_sides().len(),
            2,
            "clearing gbody on stored head producer must admit its join_body resolvent"
        );
        assert!(
            found
                .one_sides()
                .contains(&(vec![Lit::x(k)], vec![Lit::x(z)])),
            "clean producer resolvent must remain present"
        );
        assert!(
            found.one_sides().contains(&(vec![hyp], vec![Lit::x(z)])),
            "previously gated producer resolvent must appear once gbody is cleared"
        );
    }

    /// Item 1250 Layer 1 (`dl_eq.rs`): classify binary Eq by both participating literals
    /// in both arrival directions, preserve implicit unit `(false, false)` flags, classify
    /// Factor purity per pair inside the loop (so mixed `x ≈ b ∨ a ≈ b` stays available for
    /// either maximal pivot under `sel=false, gbody=true`), and preserve full selection's
    /// asymmetry (testing locality only on the maximal equality) when `sel=true`.
    #[test]
    fn eq_and_factor_split_pure_no_xy_from_mixed_non_local() {
        use super::super::dl_clause::Rooted;
        use super::super::dl_eq::Eqs;
        let mut sig = Sig::new();
        let [k, a_cls, b_cls, h_cls] = ["K", "A", "B", "H"].map(|n| sig.class(n));
        let r = sig.role("r");
        let e = sig.some_h(r, a_cls);
        let [na, nb, nc] = ["a", "b", "c"].map(|n| sig.ind(n));
        let (ix, _) = probe_ix(sig);
        let run = DlRun::new(false, Default::default());
        let lits = &run.lits;
        let dx = dix(&ix);
        let inv = inv_of(&ix, dx);
        let (ca, cb, cc) = (c(na, &ix), c(nb, &ix), c(nc, &ix));
        // Order constants c > b > a so orientations are deterministic.
        let mut cs = [ca, cb, cc];
        cs.sort_by(|&x, &y| {
            if Rooted::a_gt(x, y) {
                std::cmp::Ordering::Less
            } else if Rooted::a_gt(y, x) {
                std::cmp::Ordering::Greater
            } else {
                std::cmp::Ordering::Equal
            }
        });
        let [hi, mid, lo] = cs;
        assert!(Rooted::a_gt(hi, mid) && Rooted::a_gt(mid, lo));

        let lit_of = |v: XLit| match lits.lit(v, inv) {
            Made::Lit(l) => l,
            _ => panic!("literal"),
        };
        let hyp = lit_of(XLit::Atom(h_cls, lo));
        let eq_hi_mid = lit_of(XLit::Eq(hi, mid));
        let eq_hi_lo = lit_of(XLit::Eq(hi, lo));
        let eq_x_hi = lit_of(XLit::Eq(RTerm::X, hi));
        let eq_fx_hi = lit_of(XLit::Eq(RTerm::Fx(e), hi));
        let eq_fx_mid = lit_of(XLit::Eq(RTerm::Fx(e), mid));
        let b_hi = lit_of(XLit::Atom(b_cls, hi));
        let r_x_hi = lit_of(XLit::Role(r, RTerm::X, hi));

        let eqs = Eqs {
            ix: &ix,
            dx,
            root: false,
            query: Some(k),
        };
        let mut out = Probe {
            run: &run,
            sent: Vec::new(),
            mine: Vec::new(),
        };
        let mut guard = Guard::new(&mut out);
        let o = Rooted {
            ix: &ix,
            lits,
            inv: &inv,
            ground_total: true,
            total_named: false,
        };

        // Helper: build a store containing one processed stored clause with chosen flags.
        let mk_store = |clause: Clause, sel: bool, gbody: bool| -> State {
            let mut st = State::default();
            ds(&mut st).store.add(clause);
            let mut maxima = Vec::new();
            while let Some(i) = ds(&mut st).store.next(&ix, Some(&o), &mut maxima) {
                let s = &mut ds(&mut st).store.clauses[i as usize];
                s.sel = sel;
                s.gbody = gbody;
            }
            st
        };

        // --- A. Pure no_xy Eq (hi ≈ mid rewriting B(hi)), both arrival directions ---
        let prem_eq: Side = (vec![hyp, Lit::x(k)], vec![]);
        let prem_b: Side = (vec![hyp, Lit::x(k)], vec![]);
        // Direction 1 (on_max): new eq rewrites stored B(hi)
        let st_b_gbody = mk_store(Clause::new(vec![hyp, Lit::x(k)], vec![b_hi]), false, true);
        let st_b_plain = mk_store(Clause::new(vec![Lit::x(k)], vec![b_hi]), false, false);
        let mut f = Found::default();
        assert!(eqs.on_max(
            &st_b_plain,
            eq_hi_mid,
            &prem_eq,
            &mut f,
            &mut guard,
            false,
            true
        ));
        assert!(
            f.one_sides().is_empty(),
            "pure Eq blocked when new premise has gbody=true"
        );
        let mut f = Found::default();
        assert!(eqs.on_max(
            &st_b_gbody,
            eq_hi_mid,
            &(vec![Lit::x(k)], vec![]),
            &mut f,
            &mut guard,
            false,
            false,
        ));
        assert!(
            f.one_sides().is_empty(),
            "pure Eq blocked when target has gbody=true"
        );
        let mut f = Found::default();
        assert!(eqs.on_max(
            &st_b_plain,
            eq_hi_mid,
            &(vec![Lit::x(k)], vec![]),
            &mut f,
            &mut guard,
            false,
            false,
        ));
        assert!(
            !f.one_sides().is_empty(),
            "pure Eq allowed when both have sel=false, gbody=false"
        );

        // Direction 2 (into): new B(hi) rewritten by stored eq hi ≈ mid
        let st_eq_gbody = mk_store(
            Clause::new(vec![hyp, Lit::x(k)], vec![eq_hi_mid]),
            false,
            true,
        );
        let st_eq_plain = mk_store(Clause::new(vec![Lit::x(k)], vec![eq_hi_mid]), false, false);
        let mut f = Found::default();
        assert!(eqs.on_max(&st_eq_plain, b_hi, &prem_b, &mut f, &mut guard, false, true));
        assert!(
            f.one_sides().is_empty(),
            "pure Eq(into) blocked when new target has gbody=true"
        );
        let mut f = Found::default();
        assert!(eqs.on_max(
            &st_eq_gbody,
            b_hi,
            &(vec![Lit::x(k)], vec![]),
            &mut f,
            &mut guard,
            false,
            false,
        ));
        assert!(
            f.one_sides().is_empty(),
            "pure Eq(into) blocked when stored eq has gbody=true"
        );
        let mut f = Found::default();
        assert!(eqs.on_max(
            &st_eq_plain,
            b_hi,
            &(vec![Lit::x(k)], vec![]),
            &mut f,
            &mut guard,
            false,
            false,
        ));
        assert!(
            !f.one_sides().is_empty(),
            "pure Eq(into) allowed when both have sel=false, gbody=false"
        );

        // --- B. Mixed non-local Eq (plain-ground hi ≈ mid rewriting x ≈ hi), both directions ---
        let st_xhi_gbody = mk_store(
            Clause::new(vec![hyp, Lit::x(k)], vec![eq_x_hi]),
            false,
            true,
        );
        let mut f = Found::default();
        assert!(eqs.on_max(
            &st_xhi_gbody,
            eq_hi_mid,
            &prem_eq,
            &mut f,
            &mut guard,
            false,
            true
        ));
        assert!(
            !f.one_sides().is_empty(),
            "mixed non-local Eq (hi≈mid into x≈hi) must remain allowed under sel=false, gbody=true"
        );
        let mut f = Found::default();
        assert!(eqs.on_max(
            &st_xhi_gbody,
            eq_hi_mid,
            &prem_eq,
            &mut f,
            &mut guard,
            true,
            true
        ));
        assert!(
            f.one_sides().is_empty(),
            "mixed non-local Eq must be blocked under sel=true"
        );
        // Reverse arrival direction (into): new x ≈ hi rewritten by stored hi ≈ mid
        let mut f = Found::default();
        assert!(eqs.on_max(
            &st_eq_gbody,
            eq_x_hi,
            &prem_eq,
            &mut f,
            &mut guard,
            false,
            true
        ));
        assert!(
            !f.one_sides().is_empty(),
            "mixed non-local Eq(into) must remain allowed under sel=false, gbody=true"
        );
        let mut f = Found::default();
        assert!(eqs.on_max(
            &st_eq_gbody,
            eq_x_hi,
            &prem_eq,
            &mut f,
            &mut guard,
            true,
            true
        ));
        assert!(
            f.one_sides().is_empty(),
            "mixed non-local Eq(into) must be blocked under sel=true"
        );

        // --- C. Query x ≈ hi rewriting implicit unit K(x) (unit has flags (false, false)) ---
        let mut st_unit = State::default();
        st_unit.subs.insert(k);
        let mut f = Found::default();
        assert!(eqs.on_max(
            &st_unit,
            eq_x_hi,
            &(vec![hyp], vec![]),
            &mut f,
            &mut guard,
            false,
            true
        ));
        assert!(
            !f.one_sides().is_empty(),
            "query x≈hi rewriting implicit unit K(x) must remain allowed under sel=false, gbody=true"
        );
        let mut f = Found::default();
        assert!(eqs.on_max(
            &st_unit,
            eq_x_hi,
            &(vec![hyp], vec![]),
            &mut f,
            &mut guard,
            true,
            true
        ));
        assert!(
            f.one_sides().is_empty(),
            "query x≈hi rewriting implicit unit K(x) must be blocked under sel=true"
        );

        // --- D. Local Eq (hi ≈ mid rewriting r(x, hi)), allowed even under sel=true ---
        let st_local = mk_store(Clause::new(vec![hyp, Lit::x(k)], vec![r_x_hi]), true, true);
        let mut f = Found::default();
        assert!(eqs.on_max(
            &st_local, eq_hi_mid, &prem_eq, &mut f, &mut guard, true, true
        ));
        assert!(
            !f.one_sides().is_empty(),
            "local Eq allowed under sel=true, gbody=true"
        );
        let mut f = Found::default();
        assert!(eqs.on_max(
            &st_eq_gbody,
            r_x_hi,
            &prem_eq,
            &mut f,
            &mut guard,
            true,
            true
        ));
        assert!(
            !f.one_sides().is_empty(),
            "local Eq(into) allowed under sel=true, gbody=true"
        );

        // --- E. Factor: pure no_xy vs mixed x ≈ hi ∨ hi ≈ mid vs sel=true asymmetry ---
        let empty_st = State::default();
        // Pure no_xy Factor: hi ≈ mid ∨ hi ≈ lo (prem has hi ≈ lo in head, pivot is hi ≈ mid)
        let prem_pure: Side = (vec![hyp, Lit::x(k)], vec![eq_hi_lo]);
        let mut f = Found::default();
        assert!(eqs.on_max(
            &empty_st, eq_hi_mid, &prem_pure, &mut f, &mut guard, false, true
        ));
        assert!(
            f.one_sides().is_empty(),
            "pure no_xy Factor must be blocked when gbody=true (even if sel=false)"
        );
        let mut f = Found::default();
        assert!(eqs.on_max(
            &empty_st, eq_hi_mid, &prem_pure, &mut f, &mut guard, false, false
        ));
        assert!(
            !f.one_sides().is_empty(),
            "pure no_xy Factor allowed when sel=false, gbody=false"
        );

        // Mixed Factor: x ≈ hi ∨ hi ≈ mid under sel=false, gbody=true for BOTH pivots!
        // Pivot 1: x ≈ hi maximal, second is hi ≈ mid
        let prem_mix1: Side = (vec![hyp, Lit::x(k)], vec![eq_hi_mid]);
        let mut f = Found::default();
        assert!(eqs.on_max(
            &empty_st, eq_x_hi, &prem_mix1, &mut f, &mut guard, false, true
        ));
        assert!(
            !f.one_sides().is_empty(),
            "mixed Factor with x≈hi maximal must stay allowed under sel=false, gbody=true"
        );
        // Pivot 2: hi ≈ mid (plain ground!) maximal, second is x ≈ hi
        let prem_mix2: Side = (vec![hyp, Lit::x(k)], vec![eq_x_hi]);
        let mut f = Found::default();
        assert!(eqs.on_max(
            &empty_st, eq_hi_mid, &prem_mix2, &mut f, &mut guard, false, true
        ));
        assert!(
            !f.one_sides().is_empty(),
            "mixed Factor with plain-ground hi≈mid maximal must stay allowed under sel=false, gbody=true"
        );

        // Full-selection asymmetry under sel=true, gbody=true:
        // Maximal pivot hi ≈ mid (non-local, s=hi) + second f(x) ≈ hi (local, shares hi):
        // fires under sel=false, gbody=true (non-vacuous), MUST be blocked under sel=true
        // because locality of the second equality does not exempt Factor!
        let prem_asym_blocked: Side = (vec![hyp, Lit::x(k)], vec![eq_fx_hi]);
        let mut f = Found::default();
        assert!(eqs.on_max(
            &empty_st,
            eq_hi_mid,
            &prem_asym_blocked,
            &mut f,
            &mut guard,
            false,
            true,
        ));
        assert!(
            !f.one_sides().is_empty(),
            "non-vacuous control: hi≈mid + f(x)≈hi factors under sel=false, gbody=true"
        );
        let mut f = Found::default();
        assert!(eqs.on_max(
            &empty_st,
            eq_hi_mid,
            &prem_asym_blocked,
            &mut f,
            &mut guard,
            true,
            true
        ));
        assert!(
            f.one_sides().is_empty(),
            "under sel=true, locality of the second equality must NOT exempt Factor"
        );
        // Maximal pivot f(x) ≈ hi (local, s=f(x)) + second f(x) ≈ mid -> allowed under sel=true!
        let prem_asym_ok: Side = (vec![hyp, Lit::x(k)], vec![eq_fx_mid]);
        let mut f = Found::default();
        assert!(eqs.on_max(
            &empty_st,
            eq_fx_hi,
            &prem_asym_ok,
            &mut f,
            &mut guard,
            true,
            true
        ));
        assert!(
            !f.one_sides().is_empty(),
            "under sel=true, locality of the maximal equality exempts Factor"
        );
    }

    /// Root clauses must never set `sel` or `gbody` even when their bodies contain ground
    /// literals, and `Stored` keeps its layout size and `Store::owned_bytes == scan_bytes`.
    #[test]
    fn root_flags_stay_false_and_stored_owned_bytes_matches_scan() {
        #[cfg(target_pointer_width = "64")]
        assert_eq!(
            std::mem::size_of::<super::super::dl_clause::Stored>(),
            64,
            "adding gbody: bool must fit inside Stored's existing alignment padding"
        );
        let mut sig = Sig::new();
        let [a, b, h, z] = ["A", "B", "H", "Z"].map(|n| sig.class(n));
        let u = sig.ind("u");
        sig.sub(u, a);
        sig.dl.clauses.push((vec![a], vec![b, z]));
        let done = saturate_seeded(sig, None, |ix, _| {
            let cu = c(u, ix);
            vec![
                // Unsubsumed ground-bodied clause that survives until dl_root::flush processes it.
                (vec![XLit::Atom(h, cu)], vec![XLit::Atom(b, cu)]),
            ]
        });
        let st = done.ctx[done.root as usize].get().unwrap().st.lock();
        let store = &dl(&st).expect("root store").store;
        assert_eq!(store.bytes(), store.scan_bytes());
        assert!(
            store
                .live_clauses()
                .any(|s| s.done && !s.c.body().is_empty()),
            "root store must have processed a live ground-bodied clause"
        );
        assert!(
            store.clauses.iter().all(|s| !s.sel && !s.gbody),
            "root clauses must keep sel=false and gbody=false"
        );
    }

    /// Item 1250 Layer 3: `marker_repair(true)` defaults to `MREPAIR_ON | MREPAIR_CF` (129),
    /// preserves mode 0 / mode 1 / TEST_MODE precedence, and handles all three M-return-cf
    /// arrival orders: denial-before-producer, producer-before-denial, and ineligible
    /// ground/Fc-bodied holder followed by an eligible holder.
    #[test]
    fn marker_repair_defaults_to_cf_and_handles_denial_arrival_orders() {
        use super::super::dl_clause::Rooted;
        assert_eq!(marker_repair(true), MREPAIR_ON | MREPAIR_CF);
        assert_eq!(marker_repair(false), 0);
        marker_test_mode(MREPAIR_ON, false);
        assert_eq!(marker_repair(true), MREPAIR_ON);
        assert_eq!(marker_repair(false), MREPAIR_ON);
        marker_test_mode(0, false);

        let mut sig = Sig::new();
        let [a, b, h, k] = ["A", "B", "H", "K"].map(|n| sig.class(n));
        let r = sig.role("r");
        let e = sig.some_h(r, a);
        let u = sig.ind("u");
        let (ix, root) = probe_ix(sig);
        let mut run = DlRun::new(false, Default::default());
        run.mrepair = MREPAIR_ON | MREPAIR_CF;
        let inv = inv_of(&ix, dix(&ix));
        let RTerm::C(cu) = c(u, &ix) else {
            unreachable!()
        };
        let lit_of = |v: XLit| match run.lits.lit(v, inv) {
            Made::Lit(l) => l,
            _ => panic!("literal"),
        };
        let ga = lit_of(XLit::Atom(a, RTerm::C(cu)));
        let gh = lit_of(XLit::Atom(h, RTerm::C(cu)));
        let gfc = lit_of(XLit::Atom(b, RTerm::Fc(e, cu)));
        let denial = Clause::new(vec![ga], vec![]);
        let cid = run.table.push(denial);
        let order = Rooted {
            ix: &ix,
            lits: &run.lits,
            inv: &inv,
            ground_total: true,
            total_named: false,
        };

        // Order 1: denial returned BEFORE eligible empty-body producer arrives.
        {
            let mut st = State::default();
            let mut out = Probe {
                run: &run,
                sent: Vec::new(),
                mine: Vec::new(),
            };
            assert!(rret(&ix, &mut st, cid, &mut out));
            assert!(out.mine.is_empty(), "no product before any producer exists");
            assert!(
                m_note(&ix, root, k, &mut st, ga, &(vec![], vec![]), &mut out),
                "late eligible producer must replay saved denial"
            );
            assert!(
                out.mine
                    .iter()
                    .any(|m| matches!(m, Concl::Sub(x) if *x == super::super::index::BOTTOM)),
                "denial-before-producer must derive BOTTOM"
            );
        }

        // Order 2: eligible empty-body producer processed BEFORE denial returns.
        {
            let mut st = State::default();
            ds(&mut st).store.add(Clause::new(vec![], vec![ga]));
            let mut max = Vec::new();
            while ds(&mut st)
                .store
                .next(&ix, Some(&order), &mut max)
                .is_some()
            {}
            let mut out = Probe {
                run: &run,
                sent: Vec::new(),
                mine: Vec::new(),
            };
            assert!(rret(&ix, &mut st, cid, &mut out));
            assert!(
                out.mine
                    .iter()
                    .any(|m| matches!(m, Concl::Sub(x) if *x == super::super::index::BOTTOM)),
                "producer-before-denial must derive BOTTOM immediately"
            );
        }

        // Order 3: ineligible ground-bodied (H(u) -> A(u)) and Fc-bodied (B(f_e(u)) -> A(u))
        // holders arrive FIRST, then denial returns (producing nothing, keeping `rets`),
        // then an eligible x-only holder (K(x) -> A(u)) arrives and derives K(x) -> ⊥!
        {
            let mut st = State::default();
            let inelig_g = Clause::new(vec![gh], vec![ga]);
            let inelig_fc = Clause::new(vec![gfc], vec![ga]);
            ds(&mut st).store.add(inelig_g.clone());
            ds(&mut st).store.add(inelig_fc.clone());
            let mut max = Vec::new();
            while ds(&mut st)
                .store
                .next(&ix, Some(&order), &mut max)
                .is_some()
            {}
            let mut out = Probe {
                run: &run,
                sent: Vec::new(),
                mine: Vec::new(),
            };
            // Ineligible holders still register in `mheld` (sending RMark to root).
            assert!(m_note(
                &ix,
                root,
                k,
                &mut st,
                ga,
                &side(&inelig_g, ga),
                &mut out
            ));
            assert!(m_note(
                &ix,
                root,
                k,
                &mut st,
                ga,
                &side(&inelig_fc, ga),
                &mut out
            ));
            assert!(
                out.sent
                    .iter()
                    .any(|(to, m)| *to == root && matches!(m, Concl::RMark(from, _) if *from == k)),
                "m_note must register holder before rejecting ineligible ground-bodied premise"
            );
            // Denial returns: recorded in `rets`, but produces NO ground-bodied conclusion.
            assert!(rret(&ix, &mut st, cid, &mut out));
            assert!(
                dl(&st)
                    .unwrap()
                    .store
                    .clauses
                    .iter()
                    .all(|s| !s.c.head().is_empty()),
                "M-return-cf must not derive ground-bodied denials from pre-existing ineligible holders"
            );
            // Late ineligible ground-bodied and Fc-bodied premises arrive AFTER `rret` has
            // saved `cid` in `rets`: m_note's late fixed-premise filter must reject both.
            assert!(m_note(
                &ix,
                root,
                k,
                &mut st,
                ga,
                &(vec![gh, Lit::x(k)], vec![]),
                &mut out
            ));
            assert!(m_note(
                &ix,
                root,
                k,
                &mut st,
                ga,
                &(vec![gfc, Lit::x(k)], vec![]),
                &mut out
            ));
            assert!(
                dl(&st)
                    .unwrap()
                    .store
                    .clauses
                    .iter()
                    .all(|s| !s.c.head().is_empty()),
                "M-return-cf must not replay saved returns against late ineligible ground/Fc-bodied premises"
            );
            // Eligible x-only holder arrives later: m_late derives K(x) -> ⊥.
            let x_only: Side = (vec![Lit::x(k)], vec![]);
            assert!(m_note(&ix, root, k, &mut st, ga, &x_only, &mut out));
            assert!(
                dl(&st)
                    .unwrap()
                    .store
                    .clauses
                    .iter()
                    .any(|s| s.c.body() == [Lit::x(k)] && s.c.head().is_empty()),
                "late x-only eligible holder must derive K(x) -> ⊥ under M-return-cf"
            );
        }
    }

    #[test]
    fn every_constant_exists_and_takes_the_global_axioms() {
        let mut s = Sig::new();
        let a = s.ind("a");
        let b = s.ind("b");
        let g = s.class("g");
        s.sub(TOP, g);
        let d = saturate_root(s);
        assert!(!d.bottom());
        for n in [a, b] {
            let u = c(n, &d.ix);
            assert!(d.has(&[XLit::Atom(n, u)]), "N_u(u) for {n}");
            assert!(d.has(&[XLit::Atom(g, u)]), "⊤ ⊑ G gives G(u) for {n}");
        }
    }

    #[test]
    fn an_assertion_through_a_disjunction_can_clash() {
        // A(a), A ⊑ B ⊔ C, B ⊑ D, C ⊑ D, A ⊓ D ⊑ ⊥
        let mut s = Sig::new();
        let na = s.ind("a");
        let [a, b, cc, dd] = ["A", "B", "C", "D"].map(|n| s.class(n));
        s.sub(na, a);
        s.sub(b, dd);
        s.sub(cc, dd);
        s.ax.disjoint.push(vec![a, dd]);
        s.dl.clauses.push((vec![a], vec![b, cc]));
        let d = saturate_root(s);
        assert!(d.bottom(), "the root derives the empty clause");
    }

    #[test]
    fn an_assertion_through_a_disjunction_keeps_both_cases() {
        // A(a), A ⊑ B ⊔ C: B(a) ∨ C(a), and no B(a) or C(a) alone
        let mut s = Sig::new();
        let na = s.ind("a");
        let [a, b, cc] = ["A", "B", "C"].map(|n| s.class(n));
        s.sub(na, a);
        s.dl.clauses.push((vec![a], vec![b, cc]));
        let d = saturate_root(s);
        assert!(!d.bottom());
        let u = c(na, &d.ix);
        assert!(d.has(&[XLit::Atom(b, u), XLit::Atom(cc, u)]));
        assert!(!d.has(&[XLit::Atom(b, u)]));
        assert!(!d.has(&[XLit::Atom(cc, u)]));
    }

    #[test]
    fn a_conjunction_of_ground_atoms_meets_at_one_constant() {
        // A(a), B(a), B(b), A ⊓ B ⊑ E: E(a) and not E(b)
        let mut s = Sig::new();
        let na = s.ind("a");
        let nb = s.ind("b");
        let [a, b, e] = ["A", "B", "E"].map(|n| s.class(n));
        let ab = s.it.conj(a, b);
        s.sub(na, a);
        s.sub(na, b);
        s.sub(nb, b);
        s.sub(ab, e);
        let d = saturate_root(s);
        assert!(d.has(&[XLit::Atom(e, c(na, &d.ix))]));
        assert!(!d.has(&[XLit::Atom(e, c(nb, &d.ix))]));
    }

    #[test]
    fn a_negative_only_existential_at_a_constant_keeps_its_told_consequence() {
        let mut s = Sig::new();
        let n = s.ind("a");
        let b = s.class("B");
        let r = s.role("r");
        let some = s.some(r, TOP);
        s.sub(some, b);
        let done = saturate_seeded(s, None, |ix, _| {
            vec![(Vec::new(), vec![XLit::Atom(some, c(n, ix))])]
        });
        let a = c(n, &done.ix);
        assert!(!done.ix.head(some).pos);
        assert!(done.has(&[XLit::Atom(b, a)]));
        assert!(!done.has(&[XLit::Role(r, a, RTerm::Fc(some, k(a)))]));
    }

    #[test]
    fn an_existential_meets_the_universals_in_either_order() {
        // {a} ⊑ ∃r.E, ⊤ ⊑ ∀r.G, {a} ⊑ ∀r.H: r(a, f(a)), E(f(a)), G(f(a)), H(f(a))
        let mut s = Sig::new();
        let na = s.ind("a");
        let [e, g, h] = ["E", "G", "H"].map(|n| s.class(n));
        let r = s.role("r");
        let some = s.some(r, e);
        let all_g = s.all(r, g);
        let all_h = s.all(r, h);
        s.sub(na, some);
        s.sub(TOP, all_g);
        s.sub(na, all_h);
        let d = saturate_root(s);
        let u = c(na, &d.ix);
        let f = RTerm::Fc(
            some,
            match u {
                RTerm::C(k) => k,
                _ => unreachable!(),
            },
        );
        assert!(d.has(&[XLit::Role(r, u, f)]));
        for x in [e, g, h] {
            assert!(d.has(&[XLit::Atom(x, f)]), "{x} over f(a)");
        }
    }

    #[test]
    fn a_universal_over_a_disjunction_keeps_its_case() {
        // {a} ⊑ ∃r.E, {a} ⊑ A ⊔ B, A ⊑ ∀r.H: A(a) ∨ B(a) gives H(f(a)) ∨ B(a), with A
        // declared after B so that A(a) is the maximal literal under the shared ground
        // order of item 804
        let mut s = Sig::new();
        let na = s.ind("a");
        let [e, b, a, h] = ["E", "B", "A", "H"].map(|n| s.class(n));
        let r = s.role("r");
        let some = s.some(r, e);
        let all_h = s.all(r, h);
        s.sub(na, some);
        s.sub(a, all_h);
        s.dl.clauses.push((vec![na], vec![a, b]));
        let d = saturate_root(s);
        let u = c(na, &d.ix);
        let RTerm::C(k) = u else { unreachable!() };
        let f = RTerm::Fc(some, k);
        assert!(d.has(&[XLit::Atom(h, f), XLit::Atom(b, u)]));
        assert!(!d.has(&[XLit::Atom(h, f)]));
    }

    #[test]
    fn disjoint_roles_clash_over_one_successor_term() {
        // {a} ⊑ ∃r.E, r ⊑ s, r and s disjoint
        let mut s = Sig::new();
        let na = s.ind("a");
        let e = s.class("E");
        let r = s.role("r");
        let t = s.role("s");
        let some = s.some(r, e);
        s.sub(na, some);
        s.ax.role_subs.push((r, t));
        s.dl.rdis
            .push(crate::classify::index::role_disjoint_pair(r, t));
        let d = saturate_root(s);
        assert!(d.bottom());
    }

    #[test]
    fn a_singleton_below_another_gives_an_equality_of_constants() {
        // {a} ⊑ {b}: a ≈ b
        let mut s = Sig::new();
        let na = s.ind("a");
        let nb = s.ind("b");
        s.sub(na, nb);
        let d = saturate_root(s);
        let (ua, ub) = (c(na, &d.ix), c(nb, &d.ix));
        assert!(d.has(&[XLit::Eq(ua.min(ub), ua.max(ub))]));
        assert!(!d.bottom());
    }

    fn k(u: RTerm) -> u32 {
        match u {
            RTerm::C(k) => k,
            _ => unreachable!(),
        }
    }

    #[test]
    fn an_equality_of_constants_moves_the_greater_constants_facts() {
        // {a} ⊑ {b}, A(a), B(b): A and B hold of the smaller constant
        let mut s = Sig::new();
        let na = s.ind("a");
        let nb = s.ind("b");
        let [a, b] = ["A", "B"].map(|n| s.class(n));
        s.sub(na, nb);
        s.sub(na, a);
        s.sub(nb, b);
        let d = saturate_root(s);
        let (ua, ub) = (c(na, &d.ix), c(nb, &d.ix));
        let lo = ua.min(ub);
        assert!(d.has(&[XLit::Atom(a, lo)]));
        assert!(d.has(&[XLit::Atom(b, lo)]));
        assert!(!d.bottom());
    }

    #[test]
    fn named_witness_facts_reach_the_cardinality_solver_in_either_order() {
        use super::super::dl_card::{CardKind, CardPremise, FillerExpr};

        for inequality in [false, true] {
            for edge_first in [false, true] {
                let mut s = Sig::new();
                let query = s.class("Q");
                let filler = s.class("F");
                let [a, b] = ["a", "b"].map(|n| s.ind(n));
                let r = s.role("r");
                // Only the algebraic solver knows the upper bound. Q allows no
                // F-neighbor, or at most one neighbor when testing inequality.
                s.dl.counting = true;
                s.dl.card.atom_to_ex.push(Some(filler));
                s.dl.card.premises.push(CardPremise {
                    holder: query,
                    role: r,
                    kind: CardKind::Max,
                    filler: if inequality {
                        FillerExpr::Top
                    } else {
                        FillerExpr::Atom(0)
                    },
                    n: u64::from(inequality),
                });
                let d = saturate_at(s, Some(query));
                let [a, b] = [a, b].map(|n| c(n, &d.ix));
                let edge = XLit::Role(r, RTerm::X, b);
                let fact = if inequality {
                    d.add_last(&[], &[XLit::Role(r, RTerm::X, a)]);
                    XLit::Ne(a, b)
                } else {
                    XLit::Atom(filler, b)
                };
                let [first, last] = if edge_first {
                    [edge, fact]
                } else {
                    [fact, edge]
                };
                d.add_last(&[], &[first]);
                assert!(!d.bottom(), "premises before {last:?} must be consistent");
                d.add_last(&[], &[last]);
                assert!(
                    d.bottom(),
                    "adding {last:?} after {first:?} must violate the bound"
                );
            }
        }
    }

    #[test]
    fn ground_comparisons_need_disjoint_singletons() {
        let mut s = Sig::new();
        let [a, b, other] = ["a", "b", "other"].map(|name| s.ind(name));
        s.disjoint_classes(vec![a, b]);
        let d = saturate_root(s);
        let [a, b, other] = [a, b, other].map(|n| c(n, &d.ix));
        let mut out = Stops::new(&d.run);
        let meter = Meter::new(Bill::Work);
        let mut compare =
            |v| super::super::dl_rules::declared_comparison(&d.ix, v, &meter, &mut out);
        assert_eq!(compare(XLit::Eq(a, b)), Some(false));
        assert_eq!(compare(XLit::Ne(b, a)), Some(true));
        assert_eq!(compare(XLit::Eq(a, other)), None);
        assert_eq!(compare(XLit::Ne(a, RTerm::C(u32::MAX))), None);
        assert_eq!(compare(XLit::Eq(RTerm::X, b)), None);
    }

    #[test]
    fn a_disjointness_scan_refusal_leaves_the_context_open() {
        for reads in [WORK_READS, METER_CHECK] {
            let mut s = Sig::new();
            let [a, b] = ["a", "b"].map(|name| s.ind(name));
            // The two individuals occur in separate disjointness sets. The scan can reach
            // the work bound at the final charge or at a periodic poll.
            for _ in 0..reads {
                for n in [a, b] {
                    let other = s.it.fresh_class();
                    s.disjoint_classes(vec![n, other]);
                }
            }
            let (ix, _) = probe_ix(s);
            for at_root in [true, false] {
                let run = DlRun::new(false, Default::default());
                let mut out = Stops::new(&run);
                out.refuse = true;
                let eq = XLit::Eq(c(a, &ix), c(b, &ix));
                let Made::Lit(eq) = run.lits.lit(eq, inv_of(&ix, dix(&ix))) else {
                    unreachable!()
                };
                let mut st = State::default();
                if at_root {
                    derive(&ix, &mut st, (vec![], vec![eq]), &mut out);
                } else {
                    super::super::dl_rules::derive(&ix, &mut st, (vec![], vec![eq]), &mut out);
                }
                assert!(st.interrupted && dl(&st).is_none());
                assert_eq!(out.polls.get(), 1);
                assert_eq!(run.work(), 1 + reads / WORK_READS);
            }
        }
    }

    #[test]
    fn different_individuals_made_equal_clash() {
        // {a} ⊑ {b}, and a and b are different
        let mut s = Sig::new();
        let na = s.ind("a");
        let nb = s.ind("b");
        s.sub(na, nb);
        s.ax.disjoint.push(vec![na, nb]);
        let d = saturate_root(s);
        assert!(d.bottom());
    }

    #[test]
    fn an_equality_below_a_ground_atom_waits_for_the_atom() {
        // {a} ⊑ {b} ⊔ C, B(b): under the shared ground order of item 804 the atom C(a) is
        // above a ≈ b, so a ≈ b ∨ C(a) stands, and once C ⊑ ⊥ resolves C(a) away the unit
        // a ≈ b rewrites B(b) to B of the smaller constant
        for bottom in [false, true] {
            let mut s = Sig::new();
            // B and C before the individuals, so that N_b(a) is maximal beside C(a)
            let [b, cc] = ["B", "C"].map(|n| s.class(n));
            let na = s.ind("a");
            let nb = s.ind("b");
            s.sub(nb, b);
            if bottom {
                s.sub(cc, BOTTOM);
            }
            s.dl.clauses.push((vec![na], vec![nb, cc]));
            let d = saturate_root(s);
            let (ua, ub) = (c(na, &d.ix), c(nb, &d.ix));
            let lo = ua.min(ub);
            let hi = ua.max(ub);
            if !bottom {
                assert!(
                    d.clauses().iter().any(|(bd, h)| bd.is_empty()
                        && h.contains(&XLit::Eq(lo, hi))
                        && h.contains(&XLit::Atom(cc, ua))),
                    "a ≈ b ∨ C(a)"
                );
                assert!(!d.bottom());
                continue;
            }
            assert!(d.has(&[XLit::Eq(lo, hi)]));
            assert!(d.has(&[XLit::Atom(b, lo)]));
            assert!(!d.bottom());
        }
    }

    #[test]
    fn a_successor_counts_under_a_holder_edge_or_filler_marker() {
        // Seed the successor directly. The front end declines the combination
        // of an explicit inverse, a nominal and a maximum until Nom is built.
        for conditional in 0..3 {
            let mut s = Sig::new();
            let [a, b] = ["a", "b"].map(|n| s.ind(n));
            let [w, m, f, h] = ["W", "M", "F", "H"].map(|n| s.class(n));
            let r = s.role("r");
            s.dl.atmost.push((m, 1, r, f));
            s.dl.counting = true;
            let done = saturate_after(s, &[w], Some(w), |ix, _| {
                let (a, b) = (c(a, ix), c(b, ix));
                let q = dix(ix).atmosts[0].2;
                let holder = XLit::Atom(m, a);
                let edge = XLit::Role(q, a, b);
                let marker = [holder, edge, XLit::Atom(h, a)][conditional];
                let mut seeds = vec![
                    (vec![marker], vec![marker]),
                    (vec![], vec![XLit::Role(r, a, RTerm::X)]),
                    (vec![], vec![XLit::Atom(f, b)]),
                ];
                for l in [holder, edge] {
                    if l != marker {
                        seeds.push((vec![], vec![l]));
                    }
                }
                let body = if conditional == 2 {
                    vec![marker]
                } else {
                    vec![]
                };
                seeds.push((body, vec![XLit::Atom(f, RTerm::X)]));
                seeds
            });
            let (a, b) = (c(a, &done.ix), c(b, &done.ix));
            let dx = dix(&done.ix);
            let inv = inv_of(&done.ix, dx);
            let marker = [
                XLit::Atom(m, a),
                XLit::Role(dx.atmosts[0].2, a, b),
                XLit::Atom(h, a),
            ][conditional]
                .canon(inv);
            let eq = XLit::Eq(RTerm::X, b).canon(inv);
            let clauses = done.clauses();
            assert!(
                clauses
                    .iter()
                    .any(|(body, head)| body == &[marker] && head == &[eq]),
                "case {conditional}: {clauses:?}"
            );
            assert!(
                !done.has(&[eq]),
                "the conditional equality must keep its marker"
            );
        }
    }

    #[test]
    fn local_maximum_qualifies_a_named_value_when_the_filler_arrives_last() {
        local_maximum_with_ground_neighbours(false, false);
    }

    #[test]
    fn local_maximum_qualifies_a_named_value_when_the_role_arrives_last() {
        local_maximum_with_ground_neighbours(false, true);
    }

    #[test]
    fn local_maximum_qualifies_a_named_values_successor_when_the_filler_arrives_last() {
        local_maximum_with_ground_neighbours(true, false);
    }

    #[test]
    fn local_maximum_qualifies_a_named_values_successor_when_the_role_arrives_last() {
        local_maximum_with_ground_neighbours(true, true);
    }

    fn local_maximum_with_ground_neighbours(ground_successor: bool, edge_last: bool) {
        let mut s = Sig::new();
        let [a, b] = ["a", "b"].map(|n| s.ind(n));
        let [w, holder, filler, condition] = ["W", "M", "Q", "D"].map(|n| s.class(n));
        let r = s.role("r");
        let sub = s.role("sub");
        let g = s.role("g");
        let e = s.some_h(g, TOP);
        s.ax.role_subs.push((sub, r));
        s.dl.atmost.push((holder, 1, r, filler));
        s.dl.counting = true;
        let neighbour = |ix: &Index| {
            if ground_successor {
                RTerm::Fc(e, k(c(a, ix)))
            } else {
                c(a, ix)
            }
        };
        let marker = |ix: &Index| XLit::Atom(condition, c(a, ix));
        let edge = |ix: &Index| (vec![], vec![XLit::Role(sub, RTerm::X, neighbour(ix))]);
        let qualification =
            |ix: &Index| (vec![marker(ix)], vec![XLit::Atom(filler, neighbour(ix))]);
        let done = saturate_after(s, &[w], Some(w), |ix, _| {
            let q = dix(ix).atmosts[0].2;
            vec![
                (vec![], vec![XLit::Atom(holder, RTerm::X)]),
                (vec![], vec![XLit::Role(q, RTerm::X, c(b, ix))]),
                if edge_last {
                    qualification(ix)
                } else {
                    edge(ix)
                },
            ]
        });
        let inv = inv_of(&done.ix, dix(&done.ix));
        let eq = XLit::Eq(neighbour(&done.ix), c(b, &done.ix)).canon(inv);
        let contains_merge = || {
            done.clauses()
                .iter()
                .any(|(body, head)| body == &[marker(&done.ix)] && head == &[eq])
        };
        assert!(!contains_merge(), "the last premise is necessary");
        let (body, head) = if edge_last {
            edge(&done.ix)
        } else {
            qualification(&done.ix)
        };
        done.add_last(&body, &head);
        assert!(
            contains_merge(),
            "missing conditional equality, edge last = {edge_last}"
        );
        assert!(!done.has(&[eq]), "the equality needs the qualifier's body");
        assert!(!done.bottom());
    }

    #[test]
    fn local_maximum_uses_an_uncarried_witness_role_when_the_holder_arrives_last() {
        local_maximum_with_uncarried_witness_role(true);
    }

    #[test]
    fn local_maximum_uses_an_uncarried_witness_role_when_the_role_arrives_last() {
        local_maximum_with_uncarried_witness_role(false);
    }

    fn local_maximum_with_uncarried_witness_role(holder_last: bool) {
        let mut s = Sig::new();
        let a = s.ind("a");
        let [w, holder] = ["W", "M"].map(|n| s.class(n));
        let r = s.role("r");
        let g = s.role("g");
        let e = s.some_h(g, TOP);
        s.dl.atmost.push((holder, 1, r, TOP));
        s.dl.counting = true;
        let hold = XLit::Atom(holder, RTerm::X);
        let edge = XLit::Role(r, RTerm::X, RTerm::Fx(e));
        let done = saturate_after(s, &[w], Some(w), |ix, _| {
            assert!(!dix(ix).carries(r));
            vec![
                (vec![], vec![XLit::Role(r, RTerm::X, c(a, ix))]),
                (vec![], vec![if holder_last { edge } else { hold }]),
            ]
        });
        let inv = inv_of(&done.ix, dix(&done.ix));
        let eq = XLit::Eq(RTerm::Fx(e), c(a, &done.ix)).canon(inv);
        assert!(!done.has(&[eq]));
        done.add_last(&[], &[if holder_last { hold } else { edge }]);
        assert!(done.has(&[eq]), "holder last = {holder_last}");
        assert!(!done.bottom());
    }

    #[test]
    fn local_maximum_counts_a_predecessor_over_an_uncarried_role() {
        let mut s = Sig::new();
        let [a, b] = ["a", "b"].map(|n| s.ind(n));
        let [w, holder, condition] = ["W", "M", "D"].map(|n| s.class(n));
        let r = s.role("r");
        let ri = s.it.role(RoleName::Inverse(ObjectProperty::new("urn:t:r")));
        let g = s.role("g");
        let [f, h] = [s.some_h(g, TOP), s.some_h(g, holder)];
        let successor = s.dl.hyp[&f];
        s.dl.atmost.push((holder, 1, ri, TOP));
        s.dl.counting = true;

        let done = saturate_after(s, &[w], Some(w), |ix, _| {
            assert!(!dix(ix).carries(r));
            let ground_successor = RTerm::Fc(h, k(c(b, ix)));
            vec![
                (vec![], vec![XLit::Atom(holder, RTerm::Fx(f))]),
                (vec![], vec![XLit::Role(r, RTerm::X, ground_successor)]),
            ]
        });
        let inv = inv_of(&done.ix, dix(&done.ix));
        let a = c(a, &done.ix);
        let b = c(b, &done.ix);
        let eq = XLit::Eq(RTerm::X, a).canon(inv);
        let marker = XLit::Atom(condition, b);
        let predecessor = XLit::Role(r, RTerm::Y, RTerm::X).canon(inv);
        let successor_merge = XLit::Eq(RTerm::Y, a).canon(inv);

        done.add_last_at(successor, &[], &[XLit::Role(ri, RTerm::X, a)]);
        let has_merge = || {
            done.clauses()
                .iter()
                .any(|(body, head)| body == &[marker] && head == &[eq])
        };
        assert!(!has_merge(), "Pred needs the uncarried role premise");
        done.add_last(&[marker], &[XLit::Eq(RTerm::Fc(h, k(b)), RTerm::Fx(f))]);
        assert!(
            done.clauses().iter().any(|(body, head)| {
                body == &[marker] && head == &[XLit::Role(r, RTerm::X, RTerm::Fx(f)).canon(inv)]
            }),
            "rooted Eq must supply the uncarried witness role"
        );
        let successor_clauses = done.clauses_of(successor);
        assert!(
            successor_clauses
                .iter()
                .any(|(body, head)| { body.contains(&predecessor) && head == &[successor_merge] }),
            "the successor must count its predecessor: {successor_clauses:?}"
        );
        assert!(has_merge(), "Pred must resolve the role guard");
        assert!(!done.has(&[eq]), "the merge needs the rewrite's condition");
        assert!(!done.bottom());
    }

    #[test]
    fn local_maximum_replays_when_an_explicit_predecessor_registers_last() {
        local_maximum_replays_for_a_first_predecessor(false, ReplayMaximum::Ordinary);
    }

    #[test]
    fn local_maximum_replays_when_a_unit_predecessor_registers_last() {
        local_maximum_replays_for_a_first_predecessor(true, ReplayMaximum::Ordinary);
    }

    #[test]
    fn local_maximum_replays_a_lazy_guard_when_an_explicit_predecessor_registers_last() {
        local_maximum_replays_for_a_first_predecessor(false, ReplayMaximum::GuardedLazy);
    }

    #[test]
    fn local_maximum_replays_a_lazy_guard_when_a_unit_predecessor_registers_last() {
        local_maximum_replays_for_a_first_predecessor(true, ReplayMaximum::GuardedLazy);
    }

    #[test]
    fn local_maximum_replays_an_unguarded_lazy_maximum_of_zero() {
        local_maximum_replays_for_a_first_predecessor(false, ReplayMaximum::UnguardedZero);
    }

    enum ReplayMaximum {
        Ordinary,
        GuardedLazy,
        UnguardedZero,
    }

    fn local_maximum_replays_for_a_first_predecessor(unit_link: bool, maximum: ReplayMaximum) {
        let mut s = Sig::new();
        let [a, b] = ["a", "b"].map(|n| s.ind(n));
        let [w, holder, condition, residual, deny_residual] =
            ["W", "M", "D", "L", "NoL"].map(|n| s.class(n));
        let r = s.role("r");
        let ri = s.it.role(RoleName::Inverse(ObjectProperty::new("urn:t:r")));
        let g = s.role("g");
        let f = s.some_h(g, holder);
        let h = s.some_h(g, TOP);
        let successor = if unit_link { holder } else { s.dl.hyp[&f] };
        let maximum_zero = matches!(maximum, ReplayMaximum::UnguardedZero);
        let lazy = !matches!(maximum, ReplayMaximum::Ordinary);
        match maximum {
            ReplayMaximum::Ordinary => s.dl.atmost.push((holder, 1, ri, TOP)),
            ReplayMaximum::GuardedLazy => {
                s.dl.lazy.push((Some(holder), 1, ri, TOP, vec![residual]));
            }
            ReplayMaximum::UnguardedZero => {
                s.dl.lazy.push((None, 0, ri, TOP, vec![residual]));
            }
        }
        if lazy {
            s.ax.disjoint.push(vec![residual, deny_residual]);
        }
        s.dl.counting = true;
        let done = saturate_after(s, &[successor], Some(w), |ix, _| {
            assert!(!dix(ix).carries(r));
            if unit_link {
                assert_eq!(ix.head(f).succ, successor);
            }
            let mut premises = vec![(vec![], vec![XLit::Atom(holder, RTerm::X)])];
            if !maximum_zero {
                premises.push((vec![], vec![XLit::Role(ri, RTerm::X, c(a, ix))]));
            }
            premises
        });
        let inv = inv_of(&done.ix, dix(&done.ix));
        let a = c(a, &done.ix);
        let ground_successor = RTerm::Fc(h, k(c(b, &done.ix)));
        let marker = XLit::Atom(condition, c(b, &done.ix));
        let predecessor = XLit::Role(r, RTerm::Y, RTerm::X).canon(inv);
        let mut parent_head = Vec::new();
        let mut successor_head = Vec::new();
        if !maximum_zero {
            parent_head.push(XLit::Eq(RTerm::X, a).canon(inv));
            successor_head.push(XLit::Eq(RTerm::Y, a).canon(inv));
        }
        if lazy {
            successor_head.push(XLit::Atom(residual, RTerm::X));
        }
        let has_guarded_product = || {
            done.clauses_of(successor).iter().any(|(body, head)| {
                body == &[predecessor]
                    && head.len() == successor_head.len()
                    && successor_head.iter().all(|lit| head.contains(lit))
            })
        };
        let has_parent_product = || {
            done.clauses()
                .iter()
                .any(|(body, head)| body == &[marker] && head == &parent_head)
        };
        assert!(!has_guarded_product());
        if unit_link {
            done.add_unit(w, f);
        } else {
            done.add_last(&[], &[XLit::Role(g, RTerm::X, RTerm::Fx(f))]);
        }
        assert!(
            has_guarded_product(),
            "the first link must replay the maximum"
        );
        assert!(!has_parent_product(), "the uncarried role is still missing");
        if maximum_zero {
            assert!(!done.bottom());
            return;
        }

        if lazy {
            done.add_last_at(successor, &[], &[XLit::Atom(deny_residual, RTerm::X)]);
        }
        done.add_last(&[], &[XLit::Role(r, RTerm::X, ground_successor)]);
        done.add_last(&[marker], &[XLit::Eq(ground_successor, RTerm::Fx(f))]);
        assert!(has_parent_product(), "Pred must resolve the replayed guard");
        assert!(
            !done.has(&parent_head),
            "the rewrite's condition is necessary"
        );
        assert!(!done.bottom());
    }

    #[test]
    fn local_maximum_uses_predecessor_qualification_when_the_link_arrives_last() {
        let mut s = Sig::new();
        let a = s.ind("a");
        let [w, holder, filler] = ["W", "M", "Q"].map(|n| s.class(n));
        let r = s.role("r");
        let g = s.role("g");
        let f = s.some_h(g, TOP);
        let successor = s.dl.hyp[&f];
        s.dl.atmost.push((holder, 1, r, filler));
        s.dl.counting = true;
        let done = saturate_after(s, &[successor], Some(w), |ix, _| {
            assert!(!dix(ix).carries(r));
            vec![(vec![], vec![XLit::Atom(filler, RTerm::X)])]
        });
        let dx = dix(&done.ix);
        let inv = inv_of(&done.ix, dx);
        let a = c(a, &done.ix);
        let merge = XLit::Eq(RTerm::Fx(f), a).canon(inv);
        done.add_last(&[], &[XLit::Atom(holder, RTerm::X)]);
        done.add_last(&[], &[XLit::Role(dx.atmosts[0].2, RTerm::X, a)]);
        assert!(!done.has(&[merge]));
        done.add_last(&[], &[XLit::Role(r, RTerm::X, RTerm::Fx(f))]);
        assert!(done.has(&[merge]));
        assert!(!done.bottom());
    }

    #[test]
    fn local_maximum_qualifies_an_uncarried_predecessor_role_at_its_successor() {
        let mut s = Sig::new();
        let a = s.ind("a");
        let [w, holder, filler] = ["W", "M", "Q"].map(|n| s.class(n));
        let r = s.role("r");
        let g = s.role("g");
        let f = s.some_h(g, TOP);
        let successor = s.dl.hyp[&f];
        s.dl.atmost.push((holder, 1, r, filler));
        s.dl.counting = true;
        let done = saturate_after(s, &[w], Some(w), |ix, _| {
            let dx = dix(ix);
            assert!(!dx.carries(r));
            let q = dx.atmosts[0].2;
            vec![
                (vec![], vec![XLit::Atom(holder, RTerm::X)]),
                (vec![], vec![XLit::Role(q, RTerm::X, c(a, ix))]),
                (vec![], vec![XLit::Role(r, RTerm::X, RTerm::Fx(f))]),
            ]
        });
        let inv = inv_of(&done.ix, dix(&done.ix));
        let merge = XLit::Eq(RTerm::Fx(f), c(a, &done.ix)).canon(inv);
        assert!(!done.has(&[merge]), "the filler is necessary");
        done.add_last_at(successor, &[], &[XLit::Atom(filler, RTerm::X)]);
        assert!(done.has(&[merge]));
        assert!(!done.bottom());
    }

    #[test]
    fn local_maximum_qualifies_an_uncarried_inverse_witness_role_when_the_filler_arrives_last() {
        let mut s = Sig::new();
        let a = s.ind("a");
        let [w, holder, filler] = ["W", "M", "Q"].map(|n| s.class(n));
        let r = s.role("r");
        let ri = s.it.role(RoleName::Inverse(ObjectProperty::new("urn:t:r")));
        let g = s.role("g");
        let f = s.some_h(g, TOP);
        let successor = s.dl.hyp[&f];
        s.dl.atmost.push((holder, 1, ri, filler));
        s.dl.counting = true;
        let done = saturate_after(s, &[w], Some(w), |ix, _| {
            assert!(!dix(ix).carries(r));
            vec![
                (vec![], vec![XLit::Atom(holder, RTerm::Fx(f))]),
                (vec![], vec![XLit::Role(r, RTerm::X, RTerm::Fx(f))]),
            ]
        });
        let dx = dix(&done.ix);
        let inv = inv_of(&done.ix, dx);
        let a = c(a, &done.ix);
        done.add_last_at(successor, &[], &[XLit::Role(dx.atmosts[0].2, RTerm::X, a)]);
        let merge = XLit::Eq(RTerm::X, a).canon(inv);
        assert!(!done.has(&[merge]), "the filler is necessary");
        done.add_last(&[], &[XLit::Atom(filler, RTerm::X)]);
        assert!(done.has(&[merge]));
        assert!(!done.bottom());
    }

    #[test]
    fn local_maximum_of_two_counts_the_predecessor_and_both_kinds_of_successor() {
        for ground_successor in [false, true] {
            let mut s = Sig::new();
            let a = s.ind("a");
            let [w, holder, condition] = ["W", "M", "D"].map(|n| s.class(n));
            let r = s.role("r");
            let ri = s.it.role(RoleName::Inverse(ObjectProperty::new("urn:t:r")));
            let e = s.some_h(ri, TOP);
            s.dl.atmost.push((holder, 2, r, TOP));
            s.dl.counting = true;
            let neighbour = |ix: &Index| {
                if ground_successor {
                    RTerm::Fc(e, k(c(a, ix)))
                } else {
                    c(a, ix)
                }
            };
            let done = saturate_after(s, &[w], Some(w), |ix, _| {
                assert!(dix(ix).carries(ri));
                vec![
                    (vec![], vec![XLit::Atom(holder, RTerm::X)]),
                    (vec![], vec![XLit::Role(r, RTerm::X, RTerm::Fx(e))]),
                ]
            });
            let inv = inv_of(&done.ix, dix(&done.ix));
            let ground_term = neighbour(&done.ix);
            let body = [
                XLit::Atom(condition, c(a, &done.ix)),
                XLit::Role(r, RTerm::X, RTerm::Y).canon(inv),
            ];
            let head = [
                XLit::Eq(RTerm::Y, RTerm::Fx(e)).canon(inv),
                XLit::Eq(RTerm::Y, ground_term).canon(inv),
                XLit::Eq(RTerm::Fx(e), ground_term).canon(inv),
            ];
            let has_product = || {
                done.clauses().iter().any(|(b, h)| {
                    b.len() == body.len()
                        && h.len() == head.len()
                        && body.iter().all(|l| b.contains(l))
                        && head.iter().all(|l| h.contains(l))
                })
            };
            assert!(!has_product(), "the ground neighbour is necessary");
            done.add_last(&body[..1], &[XLit::Role(r, RTerm::X, ground_term)]);
            assert!(
                has_product(),
                "missing three-way equality with ground successor = {ground_successor}"
            );
            assert!(
                !done.has(&head),
                "the disjunction needs both premises in its body"
            );
        }
    }

    /// A root store with processed role premises. The caller supplies the holder
    /// last so its one application enumerates exactly the requested subsets.
    fn counting_store(maximum: u32, neighbours: usize) -> (Index, DlRun, State, Lit) {
        let mut s = Sig::new();
        let a = s.ind("a");
        let m = s.class("M");
        let r = s.role("r");
        let values: Vec<_> = (0..neighbours).map(|i| s.ind(&format!("v{i}"))).collect();
        s.dl.atmost.push((m, maximum, r, TOP));
        s.dl.counting = true;
        let (ix, _) = probe_ix(s);
        let run = DlRun::new(false, Default::default());
        let edges = values
            .into_iter()
            .map(|v| XLit::Role(r, c(a, &ix), c(v, &ix)));
        let st = indexed_counting_units(&ix, &run, edges);
        let holder = glit(&run, &ix, m, a);
        (ix, run, st, holder)
    }

    fn indexed_counting_units(
        ix: &Index,
        run: &DlRun,
        units: impl IntoIterator<Item = XLit>,
    ) -> State {
        let inv = inv_of(ix, dix(ix));
        let order = Rooted {
            ix,
            lits: &run.lits,
            inv: &inv,
            ground_total: true,
            total_named: false,
        };
        let mut st = State::default();
        let mut out = Stops::new(run);
        for v in units {
            let Made::Lit(l) = run.lits.lit(v, inv) else {
                unreachable!()
            };
            ds(&mut st).store.add(Clause::new(vec![], vec![l]));
        }
        let mut max = Vec::new();
        while let Some(i) = ds(&mut st).store.next(ix, Some(&order), &mut max) {
            index_consts(ix, ds(&mut st), &max, i, &mut out);
        }
        st
    }

    #[test]
    fn a_ground_maximum_reduces_each_disjunct_by_the_same_unit_equality() {
        for coincides in [false, true] {
            let mut s = Sig::new();
            let [a, b, c0, d] = ["a", "b", "c", "d"].map(|n| s.ind(n));
            let m = s.class("M");
            let r = s.role("r");
            let e = s.some_h(r, TOP);
            s.dl.atmost.push((m, 2, r, TOP));
            s.dl.counting = true;
            let (ix, _) = probe_ix(s);
            let run = DlRun::new(false, Default::default());
            let [a, b, c0, d] = [a, b, c0, d].map(|v| c(v, &ix));
            let fc = RTerm::Fc(e, k(a));
            let named = if coincides { b } else { d };
            let mut st = indexed_counting_units(
                &ix,
                &run,
                [
                    XLit::Eq(fc, named),
                    XLit::Role(r, a, fc),
                    XLit::Role(r, a, b),
                    XLit::Role(r, a, c0),
                ],
            );
            let inv = inv_of(&ix, dix(&ix));
            let mut out = Stops::new(&run);
            let mut guard = Guard::new(&mut out);
            let mut found = Found::default();
            assert!(count::on_max(
                &ix,
                &st,
                XLit::Atom(m, a),
                &unit(),
                false,
                &mut found,
                &mut guard
            ));
            assert_eq!(found.products_len(), usize::from(!coincides));
            if !coincides {
                drain_with_admitted(&ix, &mut st, found, &mut guard, &RootDerive);
                let pairs = [(b, c0), (b, d), (c0, d)]
                    .map(|(x, y)| run.lits.get(XLit::Eq(x, y), inv).unwrap());
                assert!(
                    ds(&mut st)
                        .store
                        .clauses
                        .iter()
                        .any(|s| s.c.body().is_empty()
                            && s.c.head().len() == 3
                            && pairs.iter().all(|l| s.c.head().contains(l)))
                );
            }
        }
    }

    #[test]
    fn a_counting_scan_charges_repeated_short_unproductive_reads() {
        let (ix, run, st, holder) = counting_store(5, 3);
        let mut out = Stops::new(&run);
        let mut guard = Guard::new(&mut out);
        let v = run.lits.view(holder, inv_of(&ix, dix(&ix)));
        let mut found = Found::default();
        let before = run.work();
        for _ in 0..32 {
            assert!(count::on_max(
                &ix,
                &st,
                v,
                &unit(),
                false,
                &mut found,
                &mut guard
            ));
        }
        // One rule, three index entries and three maximal role literals per call.
        assert_eq!(run.work() - before, (32 * 7usize).div_ceil(WORK_READS));
        assert_eq!(found.products_len(), 0);
        assert!(!found.over);
    }

    #[test]
    fn a_ground_maximum_bounds_width_subsets_and_payload() {
        for (n, neighbours) in [(12, 13), (4, 21), (4, 17)] {
            let (ix, run, st, holder) = counting_store(n, neighbours);
            let mut out = Stops::new(&run);
            let mut found = Found::default();
            let v = run.lits.view(holder, inv_of(&ix, dix(&ix)));
            // The same otherwise oversized ground inference is cut before the
            // subset bound if its given holder has a ground body.
            assert!(count::on_max(
                &ix,
                &st,
                v,
                &(vec![holder], vec![]),
                true,
                &mut found,
                &mut Guard::new(&mut out)
            ));
            assert!(!found.over && found.products_len() == 0);
            assert!(count::on_max(
                &ix,
                &st,
                v,
                &unit(),
                false,
                &mut found,
                &mut Guard::new(&mut out)
            ));
            assert!(found.over, "maximum {n} over {neighbours} neighbours");
            assert_eq!(found.products_len(), 0);
            assert_eq!(out.held, 0);
        }
    }

    #[test]
    fn a_ground_maximum_releases_scratch_and_products_when_interrupted() {
        let neighbours = 8;
        let scratch = neighbours * std::mem::size_of::<(RTerm, (u32, Lit))>()
            + (neighbours + 1) * std::mem::size_of::<usize>();
        // Refuse setup, then the first product, then a later product after some
        // subsets have succeeded. Drive the actual given-clause interruption path.
        for budget in [0, scratch, 4096] {
            let (ix, run, mut st, holder) = counting_store(2, neighbours);
            let mut out = Stops::new(&run);
            out.budget = Some(budget);
            process(
                &ix,
                &mut st,
                &Clause::new(vec![], vec![holder]),
                &[holder],
                &mut out,
            );
            assert!(ds(&mut st).store.interrupted);
            assert!(out.stopped() && !out.overflow);
            assert_eq!(out.held, 0);
            assert!(out.peak > budget);
            if budget == 0 {
                assert_eq!(out.peak, scratch);
            }
            // Inspect the product buffer before the normal caller drops it.
            let mut found = Found::default();
            let mut out = Stops::new(&run);
            out.budget = Some(budget);
            let v = run.lits.view(holder, inv_of(&ix, dix(&ix)));
            assert!(!count::on_max(
                &ix,
                &st,
                v,
                &unit(),
                false,
                &mut found,
                &mut Guard::new(&mut out)
            ));
            assert_eq!(out.held, 0);
            if budget <= scratch {
                assert_eq!(found.products_len(), 0);
            } else {
                assert!(
                    (1..56).contains(&found.products_len()),
                    "interrupted within the 56 three-element subsets"
                );
            }
        }
    }

    #[test]
    fn a_qualified_maximum_at_a_successor_of_a_constant_merges_its_values() {
        for last in 0..5 {
            let mut s = Sig::new();
            let [a, b, c0] = ["a", "b", "c"].map(|n| s.ind(n));
            let [holder, filler] = ["M", "F"].map(|n| s.class(n));
            let r = s.role("r");
            let g = s.role("g");
            let e = s.some_h(g, TOP);
            s.dl.atmost.push((holder, 1, r, filler));
            s.dl.counting = true;
            let done = saturate_seeded(s, None, |ix, _| {
                let t = RTerm::Fc(e, k(c(a, ix)));
                let mut facts = [
                    XLit::Atom(holder, t),
                    XLit::Role(r, t, c(b, ix)),
                    XLit::Role(r, t, c(c0, ix)),
                    XLit::Atom(filler, c(b, ix)),
                    XLit::Atom(filler, c(c0, ix)),
                ];
                facts.rotate_left(last);
                facts.into_iter().map(|v| (vec![], vec![v])).collect()
            });
            let (b, c0) = (c(b, &done.ix), c(c0, &done.ix));
            assert!(!done.bottom());
            assert!(done.has(&[XLit::Eq(b.min(c0), b.max(c0))]));
        }
    }

    #[test]
    fn a_minimum_s_successors_differ_in_the_root() {
        // {a} ⊑ M, M ⊑ ∃r.B1 ⊓ ∃r.B2 with f1(a) ≉ f2(a)
        let mut s = Sig::new();
        let na = s.ind("a");
        let [m, b1, b2] = ["M", "B1", "B2"].map(|n| s.class(n));
        let r = s.role("r");
        let e1 = s.some(r, b1);
        let e2 = s.some(r, b2);
        s.sub(na, m);
        s.sub(m, e1);
        s.sub(m, e2);
        s.dl.ne.push((m, vec![e1, e2]));
        s.dl.counting = true;
        let d = saturate_root(s);
        let u = k(c(na, &d.ix));
        let (f1, f2) = (RTerm::Fc(e1, u), RTerm::Fc(e2, u));
        assert!(d.has(&[XLit::Ne(f1.min(f2), f1.max(f2))]));
    }

    #[test]
    fn a_context_in_a_singleton_holds_its_facts_of_the_constant() {
        // A ⊑ {o}, A ⊑ B ⊔ C: in A's context A(o), and B(o) ∨ C(x), B(x) ∨ C(o)
        let mut s = Sig::new();
        let no = s.ind("o");
        let [a, b, cc] = ["A", "B", "C"].map(|n| s.class(n));
        s.sub(a, no);
        s.dl.clauses.push((vec![a], vec![b, cc]));
        let d = saturate_at(s, Some(a));
        let o = c(no, &d.ix);
        assert!(d.has(&[XLit::Eq(RTerm::X, o)]), "x ≈ o");
        assert!(d.has(&[XLit::Atom(a, o)]), "A(o)");
        assert!(d.has(&[XLit::Atom(no, o)]), "N_o(o)");
        // with the blocking of item 804's third departure x ≈ o rewrites the core unit
        // A(x) only, and the disjunction over x stays over x
        let mixed = d.has(&[XLit::Atom(b, o), XLit::Atom(cc, RTerm::X)])
            && d.has(&[XLit::Atom(b, RTerm::X), XLit::Atom(cc, o)]);
        assert!(!mixed);
        assert!(!d.has(&[XLit::Atom(b, o)]));
    }

    #[test]
    fn a_known_query_atom_skips_its_equality_product_and_an_unknown_atom_is_still_derived() {
        let work = |skip| {
            let mut s = Sig::new();
            let nominal = s.ind("o");
            let [a, b] = ["A", "B"].map(|name| s.class(name));
            s.sub(a, nominal);
            let mut run = DlRun::new(false, Default::default());
            run.skip_known_eq_atoms = skip;
            let result = saturate_after_with_run(s, &[ROOT], Some(a), run, |ix, _| {
                let o = c(nominal, ix);
                [a, b]
                    .map(|class| (vec![], vec![XLit::Atom(class, o)]))
                    .into()
            });
            assert!(result.subs(a) && result.subs(b));
            assert!(!result.bottom());
            result.run.work()
        };
        let control = work(false);
        let pruned = work(true);
        assert!(pruned < control, "pruned {pruned}, control {control}");
    }

    #[test]
    fn an_equality_rewrite_into_a_held_unit_is_left_out_and_the_store_stays_the_same() {
        // item 1406: Eq rewrites a literal over big by big ≈ small into one over small,
        // which a unit of the root holds in the first two cases, so the rewriting is left
        // out, and in the third the unit is missing and the rewriting is made with the
        // lever on as off
        let run = |case: usize, lever: bool| {
            let mut s = Sig::new();
            let [nu, nv] = ["u", "v"].map(|n| s.ind(n));
            let [a, cc] = ["A", "C"].map(|n| s.class(n));
            let mut run = DlRun::new(false, Default::default());
            run.eq_units = lever;
            run.rooted_subsumed = false;
            let d = saturate_after_with_run(s, &[], None, run, |ix, _| {
                let (u, v) = (c(nu, ix), c(nv, ix));
                let (big, small) = if Rooted::a_gt(u, v) { (u, v) } else { (v, u) };
                let unit = (vec![], vec![XLit::Atom(a, small)]);
                match case {
                    0 => vec![
                        unit,
                        (vec![], vec![XLit::Atom(a, big)]),
                        (vec![], vec![XLit::Eq(big, small)]),
                    ],
                    // whichever of A(big) and C(big) is maximal rewrites into a held unit
                    1 => vec![
                        unit,
                        (vec![], vec![XLit::Atom(cc, small)]),
                        (vec![], vec![XLit::Atom(a, big), XLit::Atom(cc, big)]),
                        (vec![], vec![XLit::Eq(big, small)]),
                    ],
                    _ => vec![
                        (vec![], vec![XLit::Atom(a, big), XLit::Atom(cc, big)]),
                        (vec![], vec![XLit::Eq(big, small)]),
                    ],
                }
            });
            assert!(!d.bottom());
            let mut clauses: Vec<String> = d.clauses().iter().map(|c| format!("{c:?}")).collect();
            clauses.sort();
            (d.run.work(), clauses)
        };
        for case in 0..3 {
            let (on, on_clauses) = run(case, true);
            let (off, off_clauses) = run(case, false);
            assert_eq!(on_clauses, off_clauses, "case {case}: the stored clauses");
            if case < 2 {
                assert!(on < off, "case {case}: on {on}, off {off}");
            } else {
                assert_eq!(on, off, "case {case}: no unit, nothing left out");
            }
        }
    }

    /// The conclusions that Eq makes in a context other than the root when it rewrites the
    /// stored unit A(big) by the given big ≈ small while the store holds the unit A(small),
    /// a fact the root delivered when `fact` is set (item 1406).
    fn eq_units_gate(
        lever: bool,
        promotes: bool,
        fact: bool,
        taking: bool,
        counting: bool,
    ) -> usize {
        use super::super::dl_eq::Eqs;

        let mut sig = Sig::new();
        let a = sig.class("A");
        let [nu, nv] = ["u", "v"].map(|n| sig.ind(n));
        sig.dl.counting = counting;
        let (ix, _) = probe_ix(sig);
        let dx = dix(&ix);
        let inv = inv_of(&ix, dx);
        let mut run = DlRun::new(false, Default::default());
        run.eq_units = lever;
        run.rooted_subsumed = false;
        let (cu, cv) = (c(nu, &ix), c(nv, &ix));
        let (big, small) = if Rooted::a_gt(cu, cv) {
            (cu, cv)
        } else {
            (cv, cu)
        };
        let l = |v: XLit| match run.lits.lit(v, inv) {
            Made::Lit(l) => l,
            _ => panic!("a literal"),
        };
        let (eq, a_big, a_small) = (
            l(XLit::Eq(big, small)),
            l(XLit::Atom(a, big)),
            l(XLit::Atom(a, small)),
        );
        let order = Rooted {
            ix: &ix,
            lits: &run.lits,
            inv: &inv,
            ground_total: true,
            total_named: false,
        };
        let mut st = State::default();
        let x = ds(&mut st);
        x.empty_core = promotes;
        assert!(x.store.add(Clause::new(vec![], vec![a_small])).is_some());
        x.store.clauses.last_mut().unwrap().fact = fact;
        assert!(x.store.add(Clause::new(vec![], vec![a_big])).is_some());
        let mut maxima = Vec::new();
        while x.store.next(&ix, Some(&order), &mut maxima).is_some() {}
        x.taking_fact = taking;
        let eqs = Eqs {
            ix: &ix,
            dx,
            root: false,
            query: None,
        };
        let mut out = Stops::new(&run);
        let mut guard = Guard::new(&mut out);
        let mut found = Found::default();
        assert!(eqs.on_max(&st, eq, &unit(), &mut found, &mut guard, false, false));
        drop(guard);
        found.one_sides().len()
    }

    #[test]
    fn an_equality_rewrite_into_a_held_unit_respects_the_gates_of_the_rule() {
        let made = eq_units_gate(false, false, false, false, false);
        assert!(made > 0, "the control rewrites A(big) into A(small)");
        assert_eq!(
            eq_units_gate(true, false, false, false, false),
            0,
            "a held unit"
        );
        // a context that promotes its ground facts to the root takes only a root fact
        assert_eq!(
            eq_units_gate(true, true, false, false, false),
            made,
            "a local unit"
        );
        assert_eq!(
            eq_units_gate(true, true, true, false, false),
            0,
            "a root fact"
        );
        // a context taking a root fact and a counting run keep every rewriting
        assert_eq!(
            eq_units_gate(true, false, false, true, false),
            made,
            "taking a fact"
        );
        let counting = eq_units_gate(false, false, false, false, true);
        assert_eq!(
            eq_units_gate(true, false, false, false, true),
            counting,
            "counting"
        );
    }

    #[test]
    fn left_out_equality_rewrites_into_held_units_poll_the_bounds() {
        use super::super::dl_eq::Eqs;

        let mut sig = Sig::new();
        let n = 3 * METER_CHECK;
        let classes: Vec<Ex> = (0..n).map(|i| sig.class(&format!("A{i}"))).collect();
        let [nu, nv] = ["u", "v"].map(|n| sig.ind(n));
        let (ix, _) = probe_ix(sig);
        let dx = dix(&ix);
        let inv = inv_of(&ix, dx);
        let mut run = DlRun::new(false, Default::default());
        run.eq_units = true;
        run.rooted_subsumed = false;
        let (cu, cv) = (c(nu, &ix), c(nv, &ix));
        let (big, small) = if Rooted::a_gt(cu, cv) {
            (cu, cv)
        } else {
            (cv, cu)
        };
        let l = |v: XLit| match run.lits.lit(v, inv) {
            Made::Lit(l) => l,
            _ => panic!("a literal"),
        };
        let eq = l(XLit::Eq(big, small));
        let order = Rooted {
            ix: &ix,
            lits: &run.lits,
            inv: &inv,
            ground_total: true,
            total_named: false,
        };
        let mut st = State::default();
        let store = &mut ds(&mut st).store;
        for &a in &classes {
            assert!(
                store
                    .add(Clause::new(vec![], vec![l(XLit::Atom(a, small))]))
                    .is_some()
            );
            assert!(
                store
                    .add(Clause::new(vec![], vec![l(XLit::Atom(a, big))]))
                    .is_some()
            );
        }
        let mut maxima = Vec::new();
        while store.next(&ix, Some(&order), &mut maxima).is_some() {}
        let eqs = Eqs {
            ix: &ix,
            dx,
            root: true,
            query: None,
        };
        for refuse in [false, true] {
            let mut out = Stops::new(&run);
            out.cadence = Some(Default::default());
            out.refuse = refuse;
            out.after = 1;
            let mut found = Found::default();
            let mut guard = Guard::new(&mut out);
            assert_eq!(
                eqs.on_max(&st, eq, &unit(), &mut found, &mut guard, false, false),
                !refuse
            );
            drop(guard);
            assert!(
                found.one_sides().is_empty(),
                "every rewriting is into a held unit"
            );
            assert_eq!(out.stop.get(), refuse);
            assert_eq!(out.polls.get(), if refuse { 2 } else { 3 });
        }
    }

    #[test]
    fn rooted_subsumed_skips_multi_literal_eq_and_keeps_the_store_identical() {
        // Item 1435: unlike item 1406 (held units only), rewriting `A(big) ↦ A(small)` in
        // `→ A(big) ∨ C(small) ∨ D(big)` produces `→ A(small) ∨ C(small) ∨ D(big)`, which is
        // subsumed by the 2-literal stored clause `→ A(small) ∨ C(small)` (not a unit). With
        // `eq_units = true` in both arms, `rooted_subsumed = true` leaves that rewriting out
        // and leaves the sorted stored clauses identical.
        let run_case = |lever: bool| {
            let mut s = Sig::new();
            let [nu, nv] = ["u", "v"].map(|n| s.ind(n));
            let [a, cc, dd] = ["A", "C", "D"].map(|n| s.class(n));
            let mut run = DlRun::new(false, Default::default());
            run.eq_units = true;
            run.rooted_subsumed = lever;
            let d = saturate_after_with_run(s, &[], None, run, |ix, _| {
                let (u, v) = (c(nu, ix), c(nv, ix));
                let (big, small) = if Rooted::a_gt(u, v) { (u, v) } else { (v, u) };
                vec![
                    // Under the total ground order, `D > C > A`, so `D(big)` is uniquely
                    // maximal in both clauses below. Eq rewrites `D(big) ↦ D(small)` into
                    // `→ A(small) ∨ D(small)` (exact copy) and `→ A(small) ∨ C(small) ∨ D(small)`
                    // (strictly subsumed by the 2-literal stored clause, not a unit).
                    (vec![], vec![XLit::Atom(a, small), XLit::Atom(dd, small)]),
                    (vec![], vec![XLit::Atom(a, small), XLit::Atom(dd, big)]),
                    (
                        vec![],
                        vec![
                            XLit::Atom(a, small),
                            XLit::Atom(cc, small),
                            XLit::Atom(dd, big),
                        ],
                    ),
                    (vec![], vec![XLit::Eq(big, small)]),
                ]
            });
            assert!(!d.bottom());
            let mut clauses: Vec<String> = d.clauses().iter().map(|c| format!("{c:?}")).collect();
            clauses.sort();
            (d.run.work(), clauses)
        };
        let (on, on_clauses) = run_case(true);
        let (off, off_clauses) = run_case(false);
        assert_eq!(
            on_clauses, off_clauses,
            "stored clauses must stay identical"
        );
        assert!(
            on < off,
            "multi-literal Eq subsumption must cut work: on={on}, off={off}"
        );
    }

    #[test]
    fn rooted_subsumed_respects_stability_promotion_and_counting_gates() {
        use super::super::dl_rules::{rooted_subsumed_active, stably_subsumed_with};

        let mut sig = Sig::new();
        let [a, b, p, q] = ["A", "B", "P", "Q"].map(|n| sig.class(n));
        let u = sig.ind("u");
        let (ix, _) = probe_ix(sig);
        let dx = dix(&ix);
        let inv = inv_of(&ix, dx);
        let mut run = DlRun::new(false, Default::default());
        run.rooted_subsumed = true;
        let l = |v: XLit| match run.lits.lit(v, inv) {
            Made::Lit(l) => l,
            _ => panic!("a literal"),
        };
        let cu = c(u, &ix);
        let (au, bu) = (l(XLit::Atom(a, cu)), l(XLit::Atom(b, cu)));
        let (mut head2, mut body_p) = (vec![au, bu], vec![Lit::x(p)]);
        head2.sort_unstable();
        body_p.sort_unstable();

        let mut st = State::default();
        let mut out = Stops::new(&run);
        let meter = Meter::checks();
        let mut rem = 0usize;

        // 1. Marker clause is never accepted as a subsumer.
        ds(&mut st).store.add(Clause::new(vec![au], vec![au]));
        assert!(is_marker(&dl(&st).unwrap().store.clauses[0].c));
        assert_eq!(
            stably_subsumed_with(&ix, &st, false, &[au], &[au], &mut out, &meter, &mut rem),
            Some(false),
            "marker clause must not subsume"
        );

        // 2. Body containing `X(TOP)` or `X(in st.subs)` is unstable and rejected.
        let mut st_body = State::default();
        ds(&mut st_body)
            .store
            .add(Clause::new(vec![Lit::x(TOP)], vec![au]));
        ds(&mut st_body)
            .store
            .add(Clause::new(vec![Lit::x(p)], vec![bu]));
        st_body.subs.insert(p);
        assert_eq!(
            stably_subsumed_with(
                &ix,
                &st_body,
                false,
                &[Lit::x(TOP)],
                &[au],
                &mut out,
                &meter,
                &mut rem,
            ),
            Some(false),
            "X(TOP) in subsumer body is unstable"
        );
        assert_eq!(
            stably_subsumed_with(
                &ix,
                &st_body,
                false,
                &body_p,
                &[bu],
                &mut out,
                &meter,
                &mut rem,
            ),
            Some(false),
            "X(in st.subs) in subsumer body is unstable"
        );
        // Without `p` in `st.subs`, `P(x) → B(u)` is stable.
        let mut st_body_stable = State::default();
        ds(&mut st_body_stable)
            .store
            .add(Clause::new(vec![Lit::x(p)], vec![bu]));
        assert_eq!(
            stably_subsumed_with(
                &ix,
                &st_body_stable,
                false,
                &body_p,
                &[bu],
                &mut out,
                &meter,
                &mut rem,
            ),
            Some(true),
            "stable body subsumer must hit"
        );

        // 3. In a promoting context, an empty-body all-ground multi-head subsumer needs
        //    `from_root` (or `fact`), while a local copy is rejected.
        let mut st_prom = State::default();
        ds(&mut st_prom).empty_core = true;
        ds(&mut st_prom)
            .store
            .add(Clause::new(vec![], head2.clone()));
        assert_eq!(
            stably_subsumed_with(
                &ix,
                &st_prom,
                false,
                &[],
                &head2,
                &mut out,
                &meter,
                &mut rem,
            ),
            Some(false),
            "local ground multi-head clause must not skip promotion"
        );
        ds(&mut st_prom).store.clauses[0].from_root = true;
        assert_eq!(
            stably_subsumed_with(
                &ix,
                &st_prom,
                false,
                &[],
                &head2,
                &mut out,
                &meter,
                &mut rem,
            ),
            Some(true),
            "root-delivered multi-head clause skips promotion"
        );

        // 4. `taking_fact`, `taking_root_id`, `st.bottom`, and `dx.counting` disable pruning.
        assert!(rooted_subsumed_active(&ix, &st_prom, false, &out));
        ds(&mut st_prom).taking_fact = true;
        assert!(!rooted_subsumed_active(&ix, &st_prom, false, &out));
        ds(&mut st_prom).taking_fact = false;
        ds(&mut st_prom).taking_root_id = Some(0);
        assert!(!rooted_subsumed_active(&ix, &st_prom, false, &out));
        ds(&mut st_prom).taking_root_id = None;
        st_prom.bottom = true;
        assert!(!rooted_subsumed_active(&ix, &st_prom, false, &out));

        // 5. Counting disables pruning, and `dx.order` rejects a subsumer with a disjoint head `X`.
        let mut sig_cnt = Sig::new();
        let _ = sig_cnt.class("A");
        sig_cnt.dl.counting = true;
        let (ix_cnt, _) = probe_ix(sig_cnt);
        let mut st_cnt = State::default();
        let _ = ds(&mut st_cnt);
        assert!(!rooted_subsumed_active(&ix_cnt, &st_cnt, false, &out));

        let mut sig_ord = Sig::new();
        let [oa, ob] = ["OA", "OB"].map(|n| sig_ord.class(n));
        sig_ord.ax.disjoint.push(vec![oa, ob]);
        sig_ord.dl.order = true;
        let (ix_ord, _) = probe_ix(sig_ord);
        let dset = ix_ord.disjoint_of(ix_ord.head(oa))[0];
        let mut st_ord = State::default();
        st_ord.disj.insert(dset, ob);
        ds(&mut st_ord)
            .store
            .add(Clause::new(vec![Lit::x(q)], vec![Lit::x(oa)]));
        assert_eq!(
            stably_subsumed_with(
                &ix_ord,
                &st_ord,
                false,
                &[Lit::x(q)],
                &[Lit::x(oa)],
                &mut out,
                &meter,
                &mut rem,
            ),
            Some(false),
            "under dx.order, a head X(a) disjoint with st.disj is unstable"
        );
    }

    #[test]
    fn rooted_subsumed_bills_skipped_reads_and_polls_the_bounds() {
        use super::super::dl_rules::{SUBSUME_WORK_READS, stably_subsumed_with};

        let mut sig = Sig::new();
        let a = sig.class("A");
        let u = sig.ind("u");
        let (ix, _) = probe_ix(sig);
        let dx = dix(&ix);
        let inv = inv_of(&ix, dx);
        let mut run = DlRun::new(false, Default::default());
        run.rooted_subsumed = true;
        let Made::Lit(au) = run.lits.lit(XLit::Atom(a, c(u, &ix)), inv) else {
            panic!("a literal");
        };
        let mut st = State::default();
        ds(&mut st).store.add(Clause::new(vec![], vec![au]));

        // Repeated skipped checks accrue reads in `rem` and bill `1` work unit per
        // `SUBSUME_WORK_READS` reads, polling `out.go_on()` on each billed charge.
        let mut out = Stops::new(&run);
        let meter = Meter::checks();
        let mut rem = 0usize;
        let mut billed_at = None;
        for step in 1..=(SUBSUME_WORK_READS * 2) {
            assert_eq!(
                stably_subsumed_with(&ix, &st, true, &[], &[au], &mut out, &meter, &mut rem),
                Some(true)
            );
            if run.work() > 0 {
                billed_at = Some(step);
                break;
            }
        }
        assert!(
            billed_at.is_some(),
            "repeated skipped checks must bill work once reads reach SUBSUME_WORK_READS"
        );
        assert!(out.polls.get() >= 1, "billing work must poll out.go_on()");

        // When `out.go_on()` refuses on the billed poll, `stably_subsumed_with` stops with `None`.
        let mut stop_out = Stops::new(&run);
        stop_out.refuse = true;
        stop_out.after = 0;
        let stop_meter = Meter::checks();
        let mut stop_rem = SUBSUME_WORK_READS - 1;
        assert_eq!(
            stably_subsumed_with(
                &ix,
                &st,
                true,
                &[],
                &[au],
                &mut stop_out,
                &stop_meter,
                &mut stop_rem,
            ),
            None
        );
        assert!(stop_out.stop.get());
    }

    #[test]
    fn rooted_subsumed_meters_disjoint_set_lookups_in_stability_callback() {
        use super::super::dl_rules::{METER_CHECK, stably_subsumed_with};

        let mut sig = Sig::new();
        let a = sig.class("A");
        let q = sig.class("Q");
        // Put `A` into more than `METER_CHECK` disjoint sets so an unmetered `.any()` over
        // `ix.disjoint_of(ix.head(a))` would bypass `Meter`.
        for i in 0..(METER_CHECK + 64) {
            let other = sig.class(&format!("D{i}"));
            sig.ax.disjoint.push(vec![a, other]);
        }
        sig.dl.order = true;
        let (ix, _) = probe_ix(sig);
        let mut run = DlRun::new(false, Default::default());
        run.rooted_subsumed = true;

        let mut st = State::default();
        ds(&mut st)
            .store
            .add(Clause::new(vec![Lit::x(q)], vec![Lit::x(a)]));

        let mut stop_out = Stops::new(&run);
        stop_out.refuse = true;
        stop_out.after = 0;
        let stop_meter = Meter::checks();
        let mut rem = 0usize;
        assert_eq!(
            stably_subsumed_with(
                &ix,
                &st,
                false,
                &[Lit::x(q)],
                &[Lit::x(a)],
                &mut stop_out,
                &stop_meter,
                &mut rem,
            ),
            None,
            "stability callback must meter disjoint-set lookups and stop on refusal"
        );
        assert!(stop_out.stop.get());
    }

    #[test]
    fn rooted_subsumed_bills_dead_t1_cached_eq_skips_against_work_cap() {
        use super::super::dl_eq::Eqs;
        use super::super::dl_rules::SUBSUME_WORK_READS;

        struct CapSink<'a> {
            run: &'a DlRun,
            meter_reads: std::cell::Cell<usize>,
            sub_reads: std::cell::Cell<usize>,
            work: usize,
            cap: usize,
            stopped: std::cell::Cell<bool>,
        }
        impl Sink for CapSink<'_> {
            fn send(&mut self, _: Ex, _: Concl) {}
            fn me(&mut self, _: Concl) {}
            fn dl(&self) -> &DlRun {
                self.run
            }
            fn meter_reads(&self) -> Option<&std::cell::Cell<usize>> {
                Some(&self.meter_reads)
            }
            fn subsumed_reads(&self) -> Option<&std::cell::Cell<usize>> {
                Some(&self.sub_reads)
            }
            fn worked(&mut self, n: usize) {
                self.work = self.work.saturating_add(n);
                self.run.count(n);
            }
            fn go_on(&self) -> bool {
                if self.work >= self.cap || self.run.past(self.work) {
                    self.stopped.set(true);
                    return false;
                }
                true
            }
            fn stopped(&self) -> bool {
                self.stopped.get()
            }
        }

        // Build many distinct live maximal equality clauses `→ big ≈ small ∨ r_i ≈ small`
        // sharing the same `(s1, t1) = (big, small)` with incomparable residual heads (with
        // `big > r_i > small`, `big ≈ small` is uniquely maximal in each clause), plus a
        // 2-literal subsumer `→ A(small) ∨ D(small)` (bypassing `eq_units`) and a rewriting
        // premise `→ A(small) ∨ C(small) ∨ D(big)` whose `D(big) ↦ D(small)` rewrite is
        // subsumed on the first equality and cached in `dead_t1`.
        let eq_count = SUBSUME_WORK_READS * 2 + 32;
        let mut sig = Sig::new();
        let [a, cc, dd] = ["A", "C", "D"].map(|n| sig.class(n));
        let ind_names: Vec<Ex> = (0..(eq_count + 2))
            .map(|i| sig.ind(&format!("u{i}")))
            .collect();
        let (ix, _) = probe_ix(sig);
        let dx = dix(&ix);
        let inv = inv_of(&ix, dx);
        let mut consts: Vec<RTerm> = ind_names.iter().map(|&n| c(n, &ix)).collect();
        consts.sort_by(|&x, &y| {
            if x == y {
                std::cmp::Ordering::Equal
            } else if Rooted::a_gt(x, y) {
                std::cmp::Ordering::Greater
            } else {
                std::cmp::Ordering::Less
            }
        });
        let small = consts[0];
        let big = *consts.last().unwrap();
        let mid = &consts[1..consts.len() - 1];
        let eqs = Eqs {
            ix: &ix,
            dx,
            root: true,
            query: None,
        };

        let setup = |rooted_subsumed: bool| {
            let mut run = DlRun::new(false, Default::default());
            run.eq_units = true;
            run.rooted_subsumed = rooted_subsumed;
            run.enable_adaptive(
                super::super::dl_rules::AdaptivePolicy::PROVISIONAL,
                false,
                true,
                Default::default(),
            );
            let lit = |v: XLit| match run.lits.lit(v, inv) {
                Made::Lit(l) => l,
                _ => panic!("expected literal"),
            };
            let eq_lit = lit(XLit::Eq(big, small));
            let a_small = lit(XLit::Atom(a, small));
            let c_small = lit(XLit::Atom(cc, small));
            let d_big = lit(XLit::Atom(dd, big));
            let d_small = lit(XLit::Atom(dd, small));
            let order = Rooted {
                ix: &ix,
                lits: &run.lits,
                inv: &inv,
                ground_total: true,
                total_named: false,
            };
            let mut st = State::default();
            let store = &mut ds(&mut st).store;
            // Subsumer `→ A(small) ∨ D(small)` (2 literals, not a unit).
            assert!(
                store
                    .add(Clause::new(vec![], vec![a_small, d_small]))
                    .is_some()
            );
            let mut maxima = Vec::new();
            assert!(store.next(&ix, Some(&order), &mut maxima).is_some());
            for &r in mid {
                let res_eq = lit(XLit::Eq(r, small));
                assert!(
                    store
                        .add(Clause::new(vec![], vec![eq_lit, res_eq]))
                        .is_some()
                );
                assert!(store.next(&ix, Some(&order), &mut maxima).is_some());
                assert_eq!(maxima, [eq_lit], "big ≈ small must be uniquely maximal");
            }
            let prem_clause = Clause::new(vec![], vec![a_small, c_small, d_big]);
            prem_clause.maximal_rooted(&order, &mut maxima);
            assert_eq!(maxima, [d_big], "D(big) must be uniquely maximal");
            (run, st, prem_clause, d_big)
        };

        // 1. Tight work cap must be crossed and refused through `dead_t1` cached skips,
        //    preserving both activation work and root work accounting.
        let (run_cap, st_cap, prem_cap, d_big_cap) = setup(true);
        let mut sink = CapSink {
            run: &run_cap,
            meter_reads: Default::default(),
            sub_reads: Default::default(),
            work: 0,
            cap: 2,
            stopped: Default::default(),
        };
        let mut found = Found::default();
        let ok = {
            let mut guard = Guard::new(&mut sink);
            eqs.on_max(
                &st_cap,
                d_big_cap,
                &side(&prem_cap, d_big_cap),
                &mut found,
                &mut guard,
                false,
                false,
            )
        };
        assert!(
            !ok,
            "cached dead_t1 skips must hit the work cap and return false"
        );
        assert!(sink.stopped.get());
        assert!(
            sink.work >= 2,
            "cached skips must bill activation work, got {}",
            sink.work
        );
        assert!(
            run_cap.root_work() >= 2,
            "cached skips in root context must bill root_work, got {}",
            run_cap.root_work()
        );

        // 2. Uncapped run with `rooted_subsumed = true` derives the same store clauses as
        //    the cache-off arm (`rooted_subsumed = false`).
        let run_uncapped = |on: bool| {
            let (run, mut st, prem_clause, d_big) = setup(on);
            let mut sink = CapSink {
                run: &run,
                meter_reads: Default::default(),
                sub_reads: Default::default(),
                work: 0,
                cap: usize::MAX,
                stopped: Default::default(),
            };
            let mut found = Found::default();
            let ok = {
                let mut guard = Guard::new(&mut sink);
                eqs.on_max(
                    &st,
                    d_big,
                    &side(&prem_clause, d_big),
                    &mut found,
                    &mut guard,
                    false,
                    false,
                )
            };
            assert!(ok);
            drain(&ix, &mut st, found, &mut sink);
            let mut live: Vec<String> = dl(&st)
                .unwrap()
                .store
                .live_clauses()
                .map(|s| format!("{:?}", s.c))
                .collect();
            live.sort();
            (live, sink.work)
        };
        let (on_clauses, on_work) = run_uncapped(true);
        let (off_clauses, off_work) = run_uncapped(false);
        assert_eq!(on_clauses, off_clauses);
        assert!(
            on_work >= 2,
            "uncapped cached skips still bill work: {on_work}"
        );
        assert!(
            on_work < off_work,
            "cached skips must use far less work than deriving all {eq_count} clauses: on={on_work}, off={off_work}"
        );
    }

    #[test]
    fn known_query_equality_pruning_preserves_both_orders_and_late_units() {
        use super::super::dl_eq::Eqs;

        let mut sig = Sig::new();
        let [query, b, p, q, r, s] = ["Query", "B", "P", "Q", "R", "S"].map(|n| sig.class(n));
        let nominal = sig.ind("u");
        let (ix, _) = probe_ix(sig);
        let dx = dix(&ix);
        let inv = inv_of(&ix, dx);
        let u = c(nominal, &ix);
        let eqs = Eqs {
            ix: &ix,
            dx,
            root: false,
            query: Some(query),
        };
        for skip in [false, true] {
            let mut run = DlRun::new(false, Default::default());
            run.skip_known_eq_atoms = skip;
            let Made::Lit(eq) = run.lits.lit(XLit::Eq(RTerm::X, u), inv) else {
                panic!("x ≈ u must be a literal");
            };
            let atom = glit(&run, &ix, b, nominal);
            let eq_clause = Clause::new(vec![Lit::x(p)], vec![eq, Lit::y(r)]);
            let atom_clause = Clause::new(vec![Lit::x(q)], vec![atom, Lit::y(s)]);
            let order = Rooted {
                ix: &ix,
                lits: &run.lits,
                inv: &inv,
                ground_total: true,
                total_named: false,
            };
            for (old, old_max, given, given_max) in [
                (&eq_clause, eq, &atom_clause, atom),
                (&atom_clause, atom, &eq_clause, eq),
            ] {
                let mut st = State::default();
                let store = &mut ds(&mut st).store;
                assert!(store.add(old.clone()).is_some());
                let mut maxima = Vec::new();
                assert!(store.next(&ix, Some(&order), &mut maxima).is_some());
                assert_eq!(maxima, [old_max]);
                given.maximal_rooted(&order, &mut maxima);
                assert_eq!(maxima, [given_max]);
                let retained = |st: &State| {
                    let mut out = Stops::new(&run);
                    let mut guard = Guard::new(&mut out);
                    let mut found = Found::default();
                    assert!(eqs.on_max(
                        st,
                        given_max,
                        &side(given, given_max),
                        &mut found,
                        &mut guard,
                        false,
                        false,
                    ));
                    let mut sides = found.one_sides();
                    for (body, head) in &mut sides {
                        body.sort_unstable();
                        head.sort_unstable();
                    }
                    sides
                };
                let mut body = vec![Lit::x(p), Lit::x(q)];
                let mut head = vec![Lit::x(b), Lit::y(r), Lit::y(s)];
                body.sort_unstable();
                head.sort_unstable();
                let expected = vec![(body, head)];
                assert_eq!(retained(&st), expected, "before the unit arrives");

                st.subs.insert(b);
                let after = retained(&st);
                if skip {
                    assert!(after.is_empty(), "the unit subsumes the whole product");
                } else {
                    assert_eq!(after, expected, "the control still constructs the product");
                }
            }
        }
    }

    #[test]
    fn conditional_mixed_equality_makes_the_diagonal_in_both_arrival_orders() {
        use super::super::dl_eq::Eqs;

        let mut sig = Sig::new();
        let [p, q, a, b] = ["P", "Q", "A", "B"].map(|n| sig.class(n));
        let nominal = sig.ind("u");
        let property = ObjectProperty::new("urn:t:r");
        let role = sig.it.role(RoleName::Object(property.clone()));
        let inverse = sig.it.role(RoleName::Inverse(property));
        let diagonal = sig.it.node(Node::SelfLoop(role));
        sig.sub(diagonal, diagonal);
        let (ix, _) = probe_ix(sig);
        let dx = dix(&ix);
        let inv = inv_of(&ix, dx);
        let u = c(nominal, &ix);
        let run = DlRun::new(false, Default::default());
        let make = |v| match run.lits.lit(v, inv) {
            Made::Lit(l) => l,
            _ => panic!("a context literal"),
        };
        let eqs = Eqs {
            ix: &ix,
            dx,
            root: false,
            query: None,
        };
        let order = Rooted {
            ix: &ix,
            lits: &run.lits,
            inv: &inv,
            ground_total: true,
            total_named: false,
        };
        let eq = make(XLit::Eq(RTerm::X, u));
        let equality = Clause::new(vec![Lit::x(p)], vec![eq, Lit::y(a)]);
        for r in [role, inverse] {
            let edge = make(XLit::Role(r, RTerm::X, u));
            let relation = Clause::new(vec![Lit::x(q)], vec![edge, Lit::y(b)]);
            for (old, old_max, given, given_max) in [
                (&equality, eq, &relation, edge),
                (&relation, edge, &equality, eq),
            ] {
                let mut st = State::default();
                let store = &mut ds(&mut st).store;
                assert!(store.add(old.clone()).is_some());
                let mut maxima = Vec::new();
                assert!(store.next(&ix, Some(&order), &mut maxima).is_some());
                assert!(maxima.contains(&old_max));

                let mut out = Stops::new(&run);
                let mut guard = Guard::new(&mut out);
                let mut found = Found::default();
                assert!(eqs.on_max(
                    &st,
                    given_max,
                    &side(given, given_max),
                    &mut found,
                    &mut guard,
                    false,
                    false,
                ));
                let mut body = vec![Lit::x(p), Lit::x(q)];
                body.sort_unstable();
                let mut sides = found.one_sides();
                for (b, h) in &mut sides {
                    b.sort_unstable();
                    h.sort_unstable();
                }
                for at in [RTerm::X, u] {
                    let mut head = vec![Lit::y(a), Lit::y(b), make(XLit::Atom(diagonal, at))];
                    head.sort_unstable();
                    assert!(sides.contains(&(body.clone(), head)), "{r}: {at:?}");
                }
                assert_eq!(sides.len(), 2);
            }
        }
    }

    /// Item 1450: a signature with the counted role s, its diagonal and the qualified
    /// diagonal `S(x, x) ∧ B(x)` for `H ⊑ ≤1 s.B`, and an existential restriction of g
    /// whose successor terms `f(u)` hold the maximum.
    struct SelfSig {
        s: Sig,
        u: Ex,
        v: Ex,
        h: Ex,
        b: Ex,
        p: Ex,
        role: Role,
        diagonal: Ex,
        qualified: Ex,
        e: Ex,
    }

    fn self_sig() -> SelfSig {
        let mut s = Sig::new();
        let [u, v] = ["u", "v"].map(|n| s.ind(n));
        let [h, b, p] = ["H", "B", "P"].map(|n| s.class(n));
        let role = s.role("s");
        let g = s.role("g");
        let e = s.some_h(g, TOP);
        let diagonal = s.it.node(Node::SelfLoop(role));
        let qualified = s.it.node(Node::Conj(diagonal.min(b), diagonal.max(b)));
        s.sub(diagonal, diagonal);
        s.sub(qualified, qualified);
        s.dl.atmost.push((h, 1, role, b));
        s.dl.self_counts.push((role, b, qualified));
        s.dl.counting = true;
        SelfSig {
            s,
            u,
            v,
            h,
            b,
            p,
            role,
            diagonal,
            qualified,
            e,
        }
    }

    /// The premises of the maximum over the ground holder t, with the diagonal premise
    /// conditioned on P(x), less the one at `last`, which arrives after the others are
    /// processed. Returns the holder and its neighbour.
    /// `pad` unrelated maxima follow the maximum of H, so that a long table reads its rows
    /// through the rooted dispatch of item 1535.
    fn ground_self_count(
        at_successor: bool,
        last: usize,
        pad: usize,
    ) -> (Done, RTerm, RTerm, Ex, Ex) {
        let SelfSig {
            mut s,
            u,
            v,
            h,
            b,
            p,
            role,
            diagonal,
            qualified,
            e,
        } = self_sig();
        for i in 0..pad {
            let (g, f) = (s.class(&format!("G{i}")), s.class(&format!("F{i}")));
            let r = s.role(&format!("r{i}"));
            s.dl.atmost.push((g, 1, r, f));
        }
        let mut held = None;
        let done = saturate_seeded(s, None, |ix, _| {
            let u = c(u, ix);
            let t = if at_successor { RTerm::Fc(e, k(u)) } else { u };
            let n = c(v, ix);
            let premises = [
                (vec![], vec![XLit::Atom(h, t)]),
                (vec![XLit::Atom(p, RTerm::X)], vec![XLit::Atom(diagonal, t)]),
                (vec![], vec![XLit::Atom(b, t)]),
                (vec![], vec![XLit::Role(role, t, n)]),
                (vec![], vec![XLit::Atom(b, n)]),
            ];
            held = Some((t, n, premises[last].clone()));
            premises
                .into_iter()
                .enumerate()
                .filter(|&(i, _)| i != last)
                .map(|(_, c)| c)
                .collect()
        });
        let (t, n, (body, head)) = held.unwrap();
        done.add_last(&body, &head);
        (done, t, n, p, qualified)
    }

    #[test]
    fn a_ground_holder_counts_itself_in_every_arrival_order() {
        ground_holder_counts_itself(0);
    }

    /// The rooted dispatch reads a ground atom premise's maximum rows by holder, and a
    /// self-count atom meets its rows through their diagonals, so it reads the table whole
    /// (items 1450 and 1535).
    #[test]
    fn a_ground_holder_counts_itself_beside_a_long_maximum_table() {
        let _ = super::count::dispatch_probe::take();
        ground_holder_counts_itself(super::super::dl_rules::ROOTED_DISPATCH_ROWS);
        let [lookups, _, _] = super::count::dispatch_probe::take();
        assert!(lookups > 0, "no rooted lookup used a table");
    }

    fn ground_holder_counts_itself(pad: usize) {
        for at_successor in [false, true] {
            for last in 0..5 {
                let (done, t, n, p, qualified) = ground_self_count(at_successor, last, pad);
                let inv = inv_of(&done.ix, dix(&done.ix));
                let merge = XLit::Eq(t, n).canon(inv);
                let condition = vec![XLit::Atom(p, RTerm::X)];
                let clauses = done.clauses();
                let has = |head: &[XLit]| {
                    clauses
                        .iter()
                        .any(|(b, h)| b == &condition && h.as_slice() == head)
                };
                assert!(
                    has(&[XLit::Atom(qualified, t)]),
                    "{at_successor} {last}: the qualified diagonal"
                );
                assert!(
                    has(&[merge]),
                    "{at_successor} {last}: the holder and its neighbour merge: {clauses:?}"
                );
                assert!(!done.has(&[merge]), "the condition travels");
                assert!(!done.bottom());
            }
        }
    }

    #[test]
    fn a_registered_qualified_diagonal_crosses_a_mixed_equality() {
        use super::super::dl_eq::Eqs;

        for registered in [true, false] {
            let SelfSig {
                mut s,
                u: nominal,
                p,
                qualified,
                ..
            } = self_sig();
            let [q, a, z] = ["Q", "A", "Z"].map(|n| s.class(n));
            if !registered {
                s.dl.self_counts.clear();
            }
            let (ix, _) = probe_ix(s);
            let dx = dix(&ix);
            let inv = inv_of(&ix, dx);
            let u = c(nominal, &ix);
            let run = DlRun::new(false, Default::default());
            let make = |v| match run.lits.lit(v, inv) {
                Made::Lit(l) => l,
                _ => panic!("a context literal"),
            };
            let eqs = Eqs {
                ix: &ix,
                dx,
                root: false,
                query: None,
            };
            let order = Rooted {
                ix: &ix,
                lits: &run.lits,
                inv: &inv,
                ground_total: true,
                total_named: false,
            };
            let eq = make(XLit::Eq(RTerm::X, u));
            let atom = make(XLit::Atom(qualified, RTerm::X));
            let equality = Clause::new(vec![Lit::x(p)], vec![eq, Lit::y(a)]);
            let loop_atom = Clause::new(vec![Lit::x(q)], vec![atom, Lit::y(z)]);
            for (old, old_max, given, given_max) in [
                (&equality, eq, &loop_atom, atom),
                (&loop_atom, atom, &equality, eq),
            ] {
                let mut st = State::default();
                let store = &mut ds(&mut st).store;
                assert!(store.add(old.clone()).is_some());
                let mut maxima = Vec::new();
                assert!(store.next(&ix, Some(&order), &mut maxima).is_some());
                assert!(maxima.contains(&old_max));
                let mut out = Stops::new(&run);
                let mut guard = Guard::new(&mut out);
                let mut found = Found::default();
                assert!(eqs.on_max(
                    &st,
                    given_max,
                    &side(given, given_max),
                    &mut found,
                    &mut guard,
                    false,
                    false,
                ));
                let mut body = vec![Lit::x(p), Lit::x(q)];
                body.sort_unstable();
                let mut head = vec![Lit::y(a), Lit::y(z), make(XLit::Atom(qualified, u))];
                head.sort_unstable();
                let mut sides = found.one_sides();
                for (b, h) in &mut sides {
                    b.sort_unstable();
                    h.sort_unstable();
                }
                if registered {
                    assert_eq!(sides, vec![(body, head)], "{registered}");
                } else {
                    assert!(sides.is_empty(), "an unregistered conjunction stays over x");
                }
            }
        }
    }

    /// Item 1450: the context of `at` in a run without the root, saturated once with the
    /// clauses of `first` and again after the clauses of `second` arrive.
    fn unrooted_after(
        mut s: Sig,
        at: Ex,
        first: impl FnOnce(&Index, &DlRun) -> Vec<Clause>,
        second: impl FnOnce(&Index, &DlRun) -> Vec<Clause>,
    ) -> Done {
        s.dl.counting = true;
        for set in &mut s.ax.disjoint {
            set.sort_unstable();
        }
        s.ax.dl = Some(Box::new(std::mem::take(&mut s.dl)));
        let ix = Index::build(&s.ax, &mut s.it, None, &|| false).unwrap();
        assert!(dix(&ix).root.is_none());
        let ctx: Contexts = (0..s.it.nodes.len()).map(|_| OnceLock::new()).collect();
        let run = DlRun::new(false, Default::default());
        let add = |batch: Vec<Clause>| {
            {
                let c = ctx[at as usize].get_or_init(Box::default);
                let mut st = c.st.lock();
                st.init = true;
                for clause in batch {
                    assert!(ds(&mut st).store.add(clause).is_some());
                }
            }
            saturate(&ix, &ctx, &[at], &[], &[], &test_bounds(&run)).unwrap();
        };
        add(first(&ix, &run));
        add(second(&ix, &run));
        Done {
            ix,
            ctx,
            root: at,
            run,
        }
    }

    fn packed(m: Made) -> Lit {
        match m {
            Made::Lit(l) => l,
            _ => panic!("a packed literal"),
        }
    }

    fn general(run: &DlRun, ix: &Index, v: XLit) -> Lit {
        match run.lits.lit(v, inv_of(ix, dix(ix))) {
            Made::Lit(l) => l,
            _ => panic!("a general literal"),
        }
    }

    #[test]
    fn unrooted_eq_relates_x_and_y_in_both_arrival_orders() {
        use super::super::dl_clause::Term;
        // P(x) → f(x) ≈ x or f(x) ≉ x, and Q(x) → f(x) ≈ y, in both orders: Eq gives
        // P(x) ∧ Q(x) → x ≈ y or x ≉ y in the general form
        for negative in [false, true] {
            for x_first in [true, false] {
                let mut s = Sig::new();
                let [w, p, q] = ["W", "P", "Q"].map(|n| s.class(n));
                let r = s.role("r");
                let f = s.some_h(r, TOP);
                let with_x = move |_: &Index, _: &DlRun| {
                    let l = if negative {
                        Lit::ne(Term::Fun(f), Term::X)
                    } else {
                        Lit::eq(Term::Fun(f), Term::X)
                    };
                    vec![Clause::new(vec![Lit::x(p)], vec![packed(l)])]
                };
                let with_y = move |_: &Index, _: &DlRun| {
                    vec![Clause::new(
                        vec![Lit::x(q)],
                        vec![packed(Lit::eq(Term::Fun(f), Term::Y))],
                    )]
                };
                let done = if x_first {
                    unrooted_after(s, w, with_x, with_y)
                } else {
                    unrooted_after(s, w, with_y, with_x)
                };
                let inv = inv_of(&done.ix, dix(&done.ix));
                let pair = if negative {
                    XLit::Ne(RTerm::X, RTerm::Y)
                } else {
                    XLit::Eq(RTerm::X, RTerm::Y)
                }
                .canon(inv);
                let body = [XLit::Atom(p, RTerm::X), XLit::Atom(q, RTerm::X)];
                let clauses = done.clauses();
                assert!(
                    clauses.iter().any(|(b, h)| {
                        b.len() == 2 && body.iter().all(|v| b.contains(v)) && h.as_slice() == [pair]
                    }),
                    "negative {negative}, x first {x_first}: {clauses:?}"
                );
            }
        }
    }

    #[test]
    fn an_unrooted_clause_with_x_ne_y_stays_out_of_the_pred_list() {
        for negative in [true, false] {
            let mut s = Sig::new();
            let [w, p, a] = ["W", "P", "A"].map(|n| s.class(n));
            let done = unrooted_after(
                s,
                w,
                |ix, run| {
                    let pair = if negative {
                        XLit::Ne(RTerm::X, RTerm::Y)
                    } else {
                        XLit::Eq(RTerm::X, RTerm::Y)
                    };
                    vec![Clause::new(
                        vec![Lit::x(p)],
                        vec![Lit::y(a), general(run, ix, pair)],
                    )]
                },
                |_, _| Vec::new(),
            );
            let st = done.ctx[w as usize].get().unwrap().st.lock();
            let x = dl(&st).unwrap();
            let listed = x
                .store
                .preds
                .iter()
                .any(|&i| x.store.clauses[i as usize].c.body() == [Lit::x(p)]);
            assert_eq!(listed, !negative, "listed, negative {negative}");
            // live Pred gives a clause its sent copy whether or not a predecessor exists
            let sent = x
                .store
                .clauses
                .iter()
                .any(|s| s.c.body() == [Lit::x(p)] && s.sent.is_some());
            assert_eq!(sent, !negative, "sent, negative {negative}");
        }
    }

    #[test]
    fn factor_of_two_successor_equalities_makes_no_tautology_over_x_and_y() {
        use super::super::dl_clause::Term;
        let mut s = Sig::new();
        let [w, p] = ["W", "P"].map(|n| s.class(n));
        let r = s.role("r");
        let f = s.some_h(r, TOP);
        let done = unrooted_after(
            s,
            w,
            |ix, run| {
                vec![Clause::new(
                    vec![Lit::x(p)],
                    vec![
                        general(run, ix, XLit::Eq(RTerm::X, RTerm::Y)),
                        packed(Lit::eq(Term::Fun(f), Term::X)),
                        packed(Lit::eq(Term::Fun(f), Term::Y)),
                    ],
                )]
            },
            |_, _| Vec::new(),
        );
        let inv = inv_of(&done.ix, dix(&done.ix));
        let eq = XLit::Eq(RTerm::X, RTerm::Y).canon(inv);
        let ne = XLit::Ne(RTerm::X, RTerm::Y).canon(inv);
        let clauses = done.clauses();
        assert!(
            !clauses
                .iter()
                .any(|(_, h)| h.contains(&eq) && h.contains(&ne)),
            "{clauses:?}"
        );
    }

    #[test]
    fn the_self_candidate_scan_is_metered() {
        use super::super::dl_rules::meter_probe;
        let mut s = Sig::new();
        let [w, h, g] = ["W", "H", "G"].map(|n| s.class(n));
        let role = s.role("s");
        let diagonal = s.it.node(Node::SelfLoop(role));
        s.sub(diagonal, diagonal);
        s.dl.atmost.push((h, 1, role, TOP));
        s.dl.self_counts.push((role, TOP, diagonal));
        let parts: Vec<Ex> = (0..1500).map(|i| s.class(&format!("P{i}"))).collect();
        let done = unrooted_after(
            s,
            w,
            |_, _| {
                parts
                    .iter()
                    .map(|&p| Clause::new(vec![Lit::x(p)], vec![Lit::x(diagonal)]))
                    .collect()
            },
            |_, _| {
                let _ = meter_probe::take();
                vec![Clause::new(vec![Lit::x(g)], vec![Lit::x(h)])]
            },
        );
        let (reads, checks, most) = meter_probe::take();
        assert!(reads >= 1500, "{reads} reads");
        assert!(checks >= 1, "{checks} checks");
        assert!(most <= super::super::dl_rules::METER_CHECK, "{most}");
        assert!(!done.bottom());
    }

    #[test]
    fn an_unrooted_x_ne_y_clause_asks_no_pred_growth() {
        // the Pred list is full when it is empty, so a listed clause needs its growth: the
        // clause with x ≉ y stays in its context and processes with no headroom for index
        // growth, and the x ≈ y control asks for growth and is refused
        struct NoGrowth<'a> {
            run: &'a DlRun,
            asked: usize,
        }
        impl Sink for NoGrowth<'_> {
            fn send(&mut self, _: Ex, _: Concl) {}
            fn me(&mut self, _: Concl) {}
            fn dl(&self) -> &DlRun {
                self.run
            }
            fn admit_dl(&mut self, bytes: usize) -> bool {
                self.asked += bytes;
                bytes == 0
            }
        }
        for negative in [true, false] {
            let mut s = Sig::new();
            let [p, a] = ["P", "A"].map(|n| s.class(n));
            let ix = unrooted_ix(s);
            let run = DlRun::new(false, Default::default());
            let pair = if negative {
                XLit::Ne(RTerm::X, RTerm::Y)
            } else {
                XLit::Eq(RTerm::X, RTerm::Y)
            };
            let mut store = super::super::dl_clause::Store::default();
            let clause = Clause::new(vec![Lit::x(p)], vec![Lit::y(a), general(&run, &ix, pair)]);
            assert!(store.add(clause).is_some());
            // the maximal-literal scratch is already held
            let mut max = Vec::with_capacity(4);
            let mut out = NoGrowth {
                run: &run,
                asked: 0,
            };
            let got = store.next_admitted(&ix, None, &mut max, &mut out);
            assert!(max.is_empty());
            assert_eq!(got.is_some(), negative, "negative {negative}");
            assert_eq!(
                out.asked == 0,
                negative,
                "negative {negative}: {}",
                out.asked
            );
            assert_eq!(store.interrupted, !negative, "negative {negative}");
            assert!(store.preds.is_empty());
        }
    }

    /// An index without the root whose role `s` counts its diagonal `D` with the at-most
    /// restrictions `≤1 s` of `holders` classes, and `D`.
    fn self_count_ix(s: &mut Sig, holders: usize) -> (Role, Ex, Vec<Ex>) {
        let role = s.role("s");
        let diagonal = s.it.node(Node::SelfLoop(role));
        s.sub(diagonal, diagonal);
        let hs: Vec<Ex> = (0..holders).map(|i| s.class(&format!("H{i}"))).collect();
        for &h in &hs {
            s.dl.atmost.push((h, 1, role, TOP));
        }
        s.dl.self_counts.push((role, TOP, diagonal));
        (role, diagonal, hs)
    }

    fn unrooted_ix(mut s: Sig) -> Index {
        s.dl.counting = true;
        for set in &mut s.ax.disjoint {
            set.sort_unstable();
        }
        s.ax.dl = Some(Box::new(std::mem::take(&mut s.dl)));
        let ix = Index::build(&s.ax, &mut s.it, None, &|| false).unwrap();
        assert!(dix(&ix).root.is_none());
        ix
    }

    #[test]
    fn self_rows_whose_holders_have_no_premise_check_the_bounds() {
        // 3 · METER_CHECK rows count D and none of their holders has a premise here, so
        // no row reaches the at-most rule's own meter: the rows themselves are read
        let mut s = Sig::new();
        let rows = 3 * METER_CHECK;
        let (_, diagonal, _) = self_count_ix(&mut s, rows);
        let ix = unrooted_ix(s);
        let run = DlRun::new(false, Default::default());
        for refuse in [false, true] {
            let mut st = State::default();
            let _ = ds(&mut st);
            let mut out = Stops::new(&run);
            out.refuse = refuse;
            out.grant = true;
            // the activation shares one cadence among its meters, as a saturation sink does
            out.cadence = Some(Default::default());
            let mut found = Found::default();
            let go = {
                let mut guard = Guard::new(&mut out);
                super::super::dl_rules::at_most_self(
                    &ix,
                    &st,
                    diagonal,
                    &unit(),
                    &mut found,
                    &mut guard,
                )
            };
            assert_eq!(go, !refuse);
            assert_eq!(out.polls.get(), if refuse { 1 } else { rows / METER_CHECK });
            assert_eq!(found.products_len(), 0);
            assert_eq!(out.held, 0);
        }
    }

    /// The heads of the live clauses of the context's store.
    fn live_heads(st: &mut State) -> Vec<Vec<Lit>> {
        let store = &ds(st).store;
        store
            .clauses
            .iter()
            .enumerate()
            .filter(|&(i, _)| !store.is_dead(i))
            .map(|(_, s)| s.c.head().to_vec())
            .collect()
    }

    /// Item 1705, review of `3e2a34597`: `({u} ⊓ B)(u)` says what `B(u)` says, whether
    /// or not another context of the run has interned `B(u)`. The shorter atom is
    /// interned through the admitted path.
    #[test]
    fn a_ground_conjunction_shortens_whatever_the_run_has_interned() {
        use super::super::dl_rules::derive;
        for shared in [false, true] {
            let mut s = Sig::new();
            s.dl.counting = true;
            let [other, b] = ["O", "B"].map(|n| s.class(n));
            let nu = s.ind("u");
            let both = s.it.node(Node::Conj(nu.min(b), nu.max(b)));
            let (ix, _) = probe_ix(s);
            let run = DlRun::new(false, Default::default());
            let inv = inv_of(&ix, dix(&ix));
            let u = c(nu, &ix);
            let Made::Lit(long) = run.lits.lit(XLit::Atom(both, u), inv) else {
                panic!("a literal")
            };
            if shared {
                // as a context on another worker would have made it
                run.lits.lit(XLit::Atom(b, u), inv);
            }
            let mut st = State::default();
            ds(&mut st);
            let mut out = Stops::new(&run);
            out.grant = true;
            derive(&ix, &mut st, (vec![], vec![Lit::x(other), long]), &mut out);
            assert!(!st.interrupted, "shared {shared}");
            let short = run
                .lits
                .get(XLit::Atom(b, u), inv)
                .expect("the shorter atom is interned");
            let mut want = vec![Lit::x(other), short];
            want.sort_unstable();
            assert_eq!(live_heads(&mut st), [want], "shared {shared}");
        }
    }

    /// Item 1705, review of `3e2a34597`: the scan of a conclusion's ground atoms is
    /// charged beyond the conclusion's own unit of work and answers a stop.
    #[test]
    fn the_ground_atoms_of_a_conclusion_are_read_within_the_meter() {
        use super::super::dl_rules::{derive, with_ground_truths};
        let n = 5 * WORK_READS / 2;
        let mut s = Sig::new();
        s.dl.counting = true;
        let other = s.class("O");
        let bs: Vec<Ex> = (0..n).map(|i| s.class(&format!("B{i}"))).collect();
        let nu = s.ind("u");
        let (ix, _) = probe_ix(s);
        let run = DlRun::new(false, Default::default());
        let mut head = vec![Lit::x(other)];
        head.extend(bs.iter().map(|&b| glit(&run, &ix, b, nu)));
        let attempt = |truths: bool, refuse: bool| {
            let mut st = State::default();
            ds(&mut st);
            let mut out = Stops::new(&run);
            out.grant = true;
            out.refuse = refuse;
            with_ground_truths(truths, || {
                derive(&ix, &mut st, (vec![], head.clone()), &mut out)
            });
            (st.interrupted, live_heads(&mut st).len(), out.polls.get())
        };
        let (interrupted, stored, without) = attempt(false, false);
        assert!(!interrupted && stored == 1);
        let (interrupted, stored, with) = attempt(true, false);
        assert!(!interrupted && stored == 1);
        // the conclusion's unit of work covers the first reads and each further block
        // checks the bounds
        assert!(with >= without + 2, "{with} {without}");
        // a refusal at the first of them stops the scan with nothing stored
        let (interrupted, stored, _) = attempt(true, true);
        assert!(interrupted && stored == 0);
    }

    /// Item 1705, review of `3e2a34597`: a stored edge whose clause holds the new edge
    /// is covered when the new premise holds no equality, which reads the premise's
    /// whole head. A wide head is charged and checks the bounds.
    #[test]
    fn a_covered_edge_reads_its_wide_premise_within_the_meter() {
        use super::super::dl_clause::Rooted;
        use super::count::local_edges;
        let n = 4096;
        let mut s = Sig::new();
        s.dl.counting = true;
        let r = s.role("r");
        let ws: Vec<Ex> = (0..n).map(|i| s.class(&format!("W{i}"))).collect();
        let [na, nb] = ["a", "b"].map(|name| s.ind(name));
        let (ix, _) = probe_ix(s);
        let run = DlRun::new(false, Default::default());
        let dx = dix(&ix);
        let inv = inv_of(&ix, dx);
        let edge = |to: Ex| match run.lits.lit(XLit::Role(r, RTerm::X, c(to, &ix)), inv) {
            Made::Lit(l) => l,
            _ => panic!("a literal"),
        };
        let (to_a, to_b) = (edge(na), edge(nb));
        let o = Rooted {
            ix: &ix,
            lits: &run.lits,
            inv: &inv,
            ground_total: true,
            total_named: false,
        };
        let mut st = State::default();
        let mut both = vec![to_a, to_b];
        both.sort_unstable();
        assert!(ds(&mut st).store.add(Clause::new(vec![], both)).is_some());
        let mut maxima = Vec::new();
        while ds(&mut st).store.next(&ix, Some(&o), &mut maxima).is_some() {}
        // the stored clause is listed under its maximal edge, and the other is the new one
        let listed: Vec<Lit> = ds(&mut st).store.by_xl.keys().copied().collect();
        assert_eq!(listed.len(), 1);
        let given = if listed[0] == to_a { to_b } else { to_a };
        let mut wide: Vec<Lit> = ws.iter().map(|&w| Lit::x(w)).collect();
        wide.sort_unstable();
        let prem: Side = (vec![], wide);
        let attempt = |beside: bool, refuse: Option<usize>| {
            let mut out = Stops::new(&run);
            out.refuse = refuse.is_some();
            out.after = refuse.unwrap_or(0);
            let mut found = Found::default();
            let mut seen = 0;
            let go = {
                let mut guard = Guard::new(&mut out);
                local_edges(
                    &ix,
                    &st,
                    r,
                    beside.then_some((given, &prem)),
                    &mut found,
                    &mut guard,
                    |_, _, _| {
                        seen += 1;
                        true
                    },
                )
            };
            (go, seen, out.polls.get())
        };
        let (go, seen, plain) = attempt(false, None);
        assert!(go);
        assert_eq!(seen, 1, "the stored edge is visited");
        let (go, seen, polls) = attempt(true, None);
        assert!(go);
        assert_eq!(seen, 0, "the stored edge is covered");
        assert!(polls >= plain + n / WORK_READS - 1, "{polls} {plain}");
        for k in 0..polls {
            let (go, seen, _) = attempt(true, Some(k));
            assert!(!go && seen == 0, "refused after {k}");
        }
    }

    #[test]
    fn dead_premises_of_the_diagonal_check_the_bounds() {
        // 2 · METER_CHECK premises Q(x) ∧ K_i(x) → D(x) die when Q(x) → D(x) arrives, and
        // stay in the index of D(x) ahead of it: a refusal stops in the dead prefix
        use super::super::dl_rules::{Holder, at_most};
        let mut s = Sig::new();
        let (role, diagonal, _) = self_count_ix(&mut s, 1);
        let q = s.class("Q");
        let ks: Vec<Ex> = (0..2 * METER_CHECK)
            .map(|i| s.class(&format!("K{i}")))
            .collect();
        let ix = unrooted_ix(s);
        let run = DlRun::new(false, Default::default());
        for refuse in [false, true] {
            let mut st = State::default();
            let store = &mut ds(&mut st).store;
            let mut max = Vec::new();
            for &k in &ks {
                let c = Clause::new(vec![Lit::x(q), Lit::x(k)], vec![Lit::x(diagonal)]);
                assert!(store.add(c).is_some());
            }
            while store.next(&ix, None, &mut max).is_some() {}
            assert!(
                store
                    .add(Clause::new(vec![Lit::x(q)], vec![Lit::x(diagonal)]))
                    .is_some()
            );
            while store.next(&ix, None, &mut max).is_some() {}
            assert_eq!(
                (0..store.clauses.len())
                    .filter(|&i| store.is_dead(i))
                    .count(),
                ks.len()
            );
            let holder = unit();
            let mut out = Stops::new(&run);
            out.refuse = refuse;
            out.grant = true;
            // the activation shares one cadence among its meters, as a saturation sink does
            out.cadence = Some(Default::default());
            let mut found = Found::default();
            let go = {
                let mut guard = Guard::new(&mut out);
                at_most(
                    &ix,
                    &st,
                    1,
                    role,
                    Holder::Prem(&holder),
                    None,
                    &[],
                    &mut found,
                    &mut guard,
                )
            };
            assert_eq!(go, !refuse);
            assert_eq!(out.polls.get(), if refuse { 1 } else { 2 });
            assert_eq!(found.products_len(), 0);
            assert_eq!(out.held, 0);
        }
    }

    #[test]
    fn a_wide_premise_of_the_diagonal_is_read_where_it_is_visited() {
        // one premise P(x) → D(x) ∨ C_0(y) ∨ ... ∨ C_{n-1}(y) of the diagonal. Without a
        // second candidate the rule only sizes it, which reads its head once; with the
        // fixed candidate f(x) it also copies it, which reads the head twice more
        use super::super::dl_rules::{AtMostFixed, Holder, at_most, meter_probe};
        for (copy, n) in [(false, 1024), (false, 4096), (true, 1024), (true, 4096)] {
            let mut s = Sig::new();
            let (role, diagonal, _) = self_count_ix(&mut s, 1);
            let p = s.class("P");
            let cs: Vec<Ex> = (0..n).map(|i| s.class(&format!("C{i}"))).collect();
            let f = s.some_h(role, TOP);
            let ix = unrooted_ix(s);
            let run = DlRun::new(false, Default::default());
            let mut st = State::default();
            let store = &mut ds(&mut st).store;
            let mut head = vec![Lit::x(diagonal)];
            head.extend(cs.iter().map(|&c| Lit::y(c)));
            assert!(store.add(Clause::new(vec![Lit::x(p)], head)).is_some());
            let mut max = Vec::new();
            while store.next(&ix, None, &mut max).is_some() {}
            let holder = unit();
            let side = unit();
            let attempt = |refuse: Option<usize>| {
                let mut out = Stops::new(&run);
                out.refuse = refuse.is_some();
                out.after = refuse.unwrap_or(0);
                out.grant = true;
                // the activation shares one cadence among its meters, as a saturation sink does
                out.cadence = Some(Default::default());
                let mut found = Found::default();
                let go = {
                    let mut guard = Guard::new(&mut out);
                    at_most(
                        &ix,
                        &st,
                        1,
                        role,
                        Holder::Prem(&holder),
                        copy.then_some(AtMostFixed::Edge(RTerm::Fx(f), &side, None)),
                        &[],
                        &mut found,
                        &mut guard,
                    )
                };
                (go, found.products_len(), out.held, out.polls.get())
            };
            let _ = meter_probe::take();
            let _ = meter_probe::take_gap();
            let (go, products, _, polls) = attempt(None);
            let (reads, checks, between) = meter_probe::take();
            let made = meter_probe::take_gap();
            let need = if copy { 3 * n } else { n };
            assert!(go, "copy {copy}, n {n}");
            assert_eq!(products, usize::from(copy), "copy {copy}, n {n}");
            assert!(reads >= need, "copy {copy}, n {n}: {reads} reads of {need}");
            assert!(between <= METER_CHECK, "copy {copy}, n {n}: {between}");
            assert!(
                (METER_CHECK / 2..=METER_CHECK).contains(&made),
                "copy {copy}, n {n}: {made} visits between two checks"
            );
            assert!(
                checks >= reads / METER_CHECK && polls >= checks,
                "copy {copy}, n {n}: {checks} checks, {polls} polls"
            );
            // a refusal at any check stops the rule with nothing kept or held
            for k in 0..polls {
                let (go, products, held, _) = attempt(Some(k));
                assert!(!go, "copy {copy}, n {n}, refused after {k}");
                assert_eq!(products, 0, "copy {copy}, n {n}, refused after {k}");
                assert_eq!(held, 0, "copy {copy}, n {n}, refused after {k}");
            }
        }
    }

    #[test]
    fn a_wide_diagonal_that_arrives_last_is_copied_where_it_is_read() {
        // ≤1 s of H, with H(x) and the unit successor of ∃s.⊤ already here: the diagonal
        // P(x) → D(x) ∨ C_0(y) ∨ ... ∨ C_{n-1}(y) arrives last and is the fixed candidate x,
        // whose premise the product copies in spans of the meter
        use super::super::dl_rules::meter_probe;
        let n = 4096;
        let mut s = Sig::new();
        let (role, diagonal, hs) = self_count_ix(&mut s, 1);
        let [p, g] = ["P", "G"].map(|c| s.class(c));
        let cs: Vec<Ex> = (0..n).map(|i| s.class(&format!("C{i}"))).collect();
        let e = s.some_h(role, TOP);
        let ix = unrooted_ix(s);
        let run = DlRun::new(false, Default::default());
        let mut st = State::default();
        st.subs.insert(e);
        let store = &mut ds(&mut st).store;
        assert!(
            store
                .add(Clause::new(vec![Lit::x(g)], vec![Lit::x(hs[0])]))
                .is_some()
        );
        let mut max = Vec::new();
        while store.next(&ix, None, &mut max).is_some() {}
        let prem: Side = (vec![Lit::x(p)], cs.iter().map(|&c| Lit::y(c)).collect());
        let attempt = |refuse: Option<usize>| {
            let mut out = Stops::new(&run);
            out.refuse = refuse.is_some();
            out.after = refuse.unwrap_or(0);
            out.grant = true;
            out.cadence = Some(Default::default());
            let mut found = Found::default();
            let go = {
                let mut guard = Guard::new(&mut out);
                super::super::dl_rules::at_most_self(
                    &ix, &st, diagonal, &prem, &mut found, &mut guard,
                )
            };
            (go, found, out.held, out.polls.get())
        };
        let _ = meter_probe::take();
        let _ = meter_probe::take_gap();
        let (go, found, _, polls) = attempt(None);
        let (reads, checks, between) = meter_probe::take();
        let made = meter_probe::take_gap();
        assert!(go);
        assert_eq!(found.products_len(), 1);
        assert!(
            found
                .product_lists(0)
                .iter()
                .any(|l| l == std::slice::from_ref(&prem)),
            "the product keeps the diagonal's premise"
        );
        // the copy reads the head once to size it and once to fill it
        assert!(reads >= 2 * n, "{reads} reads");
        assert!(between <= METER_CHECK, "{between}");
        assert!(
            (METER_CHECK / 2..=METER_CHECK).contains(&made),
            "{made} visits between two checks"
        );
        assert!(checks >= reads / METER_CHECK && polls >= checks);
        // a refusal at any check stops the rule with nothing kept or held
        for k in 0..polls {
            let (go, found, held, _) = attempt(Some(k));
            assert!(!go, "refused after {k}");
            assert_eq!(found.products_len(), 0, "refused after {k}");
            assert_eq!(held, 0, "refused after {k}");
        }
    }

    #[test]
    fn a_holder_of_many_witnesses_checks_the_bounds_and_stops_cleanly() {
        // M ⊑ ≥64 r.⊤ without the root (item 1555): a premise of M(x) gives one inequality
        // for each of the 2,016 pairs of witnesses, each a read of the rule's meter
        use super::super::dl_rules::{holder_ne, meter_probe, side_cap_bytes};
        let n = 64;
        let mut s = Sig::new();
        let [m, p] = ["M", "P"].map(|c| s.class(c));
        let r = s.role("r");
        let es: Vec<Ex> = (0..n)
            .map(|i| {
                let b = s.class(&format!("B{i}"));
                s.some(r, b)
            })
            .collect();
        s.dl.ne.push((m, es));
        let ix = unrooted_ix(s);
        let run = DlRun::new(false, Default::default());
        let pairs = n * (n - 1) / 2;
        let prem: Side = (vec![Lit::x(p)], Vec::new());
        let attempt = |refuse: Option<usize>, budget: Option<usize>| {
            let mut out = Stops::new(&run);
            out.refuse = refuse.is_some();
            out.after = refuse.unwrap_or(0);
            out.budget = budget;
            out.grant = true;
            out.cadence = Some(Default::default());
            let mut found = Found::default();
            let go = {
                let mut guard = Guard::new(&mut out);
                holder_ne(&ix, m, &prem, &mut found, &mut guard)
            };
            (go, found.one_sides(), out.held, out.polls.get())
        };
        let _ = meter_probe::take();
        let (go, sides, _, polls) = attempt(None, None);
        let (reads, checks, between) = meter_probe::take();
        assert!(go);
        assert_eq!(sides.len(), pairs);
        assert!(sides.iter().all(|(b, h)| b == &prem.0 && h.len() == 1));
        assert!(reads >= pairs, "{reads} reads");
        assert!(between <= METER_CHECK, "{between}");
        assert!(checks >= reads / METER_CHECK && polls >= checks && polls >= 1);
        // a refusal at any check stops the rule with nothing held
        for k in 0..polls {
            let (go, sides, held, _) = attempt(Some(k), None);
            assert!(!go, "refused after {k}");
            assert!(sides.len() < pairs, "refused after {k}");
            assert_eq!(held, 0, "refused after {k}");
        }
        // so does a memory bound that ten conclusions pass
        let one = side_cap_bytes(&sides[0]);
        let (go, sides, held, _) = attempt(None, Some(10 * one));
        assert!(!go);
        assert!(sides.len() <= 10);
        assert_eq!(held, 0);
    }

    #[test]
    fn known_query_equality_scans_poll_without_admitting_products() {
        use super::super::dl_eq::Eqs;

        let mut sig = Sig::new();
        let [query, b] = ["Query", "B"].map(|n| sig.class(n));
        let bodies: Vec<_> = (0..2 * METER_CHECK)
            .map(|i| Lit::x(sig.class(&format!("P{i}"))))
            .collect();
        let nominal = sig.ind("u");
        let (ix, _) = probe_ix(sig);
        let dx = dix(&ix);
        let inv = inv_of(&ix, dx);
        let mut run = DlRun::new(false, Default::default());
        run.skip_known_eq_atoms = true;
        let Made::Lit(eq) = run.lits.lit(XLit::Eq(RTerm::X, c(nominal, &ix)), inv) else {
            panic!("x ≈ u must be a literal");
        };
        let atom = glit(&run, &ix, b, nominal);
        let order = Rooted {
            ix: &ix,
            lits: &run.lits,
            inv: &inv,
            ground_total: true,
            total_named: false,
        };
        let eqs = Eqs {
            ix: &ix,
            dx,
            root: false,
            query: Some(query),
        };
        for (old, given) in [(eq, atom), (atom, eq)] {
            let mut st = State::default();
            st.subs.insert(b);
            let store = &mut ds(&mut st).store;
            for &body in &bodies {
                assert!(store.add(Clause::new(vec![body], vec![old])).is_some());
            }
            let mut maxima = Vec::new();
            while store.next(&ix, Some(&order), &mut maxima).is_some() {
                assert_eq!(maxima, [old]);
            }
            for refuse in [false, true] {
                let mut out = Stops::new(&run);
                out.refuse = refuse;
                out.after = 1;
                let mut found = Found::default();
                let mut guard = Guard::new(&mut out);
                assert_eq!(
                    eqs.on_max(&st, given, &unit(), &mut found, &mut guard, false, false),
                    !refuse,
                    "stored {old:?}, given {given:?}"
                );
                drop(guard);
                assert!(found.one_sides().is_empty());
                assert_eq!(out.asked, 0, "no product reached admission");
                assert_eq!(out.stop.get(), refuse);
                assert_eq!(out.polls.get(), if refuse { 2 } else { 4 });
            }
        }
    }

    /// Item 1521: Eq looks up the partners of `x ≈ u` that the blocking admits in place of
    /// the full scans. Each case runs `on_max` both ways, and the two must make the same
    /// conclusions in the same order under the same rule names, return the same answer and
    /// check the bounds and ask for memory the same number of times. The cases cover the
    /// query contexts of a named class and of `owl:Thing`, a successor and the root, stores
    /// with and without the unit `→ Query(x)`, non-unit and multi-maximal clauses over
    /// `Query(x)`, stored fact and selection flags, a selected premise, multi-maximal
    /// equality heads with Factor and a stored `u ≈ v` that rewrites `x ≈ u`. The other
    /// premise order stores `x ≈ u` first, with and without a stored `x ≈ f(u)`, and gives
    /// atoms over x to `on_max` and `on_unit`.
    #[test]
    fn eq_partner_lookup_matches_the_full_scans() {
        use super::super::dl_eq::Eqs;
        use std::collections::BTreeSet;

        let mut sig = Sig::new();
        let [query, b, p, q, r] = ["Query", "B", "P", "Q", "R"].map(|n| sig.class(n));
        let [nu, nv] = ["u", "v"].map(|n| sig.ind(n));
        let role = sig.role("s");
        let e = sig.some_h(role, b);
        let (ix, _) = probe_ix(sig);
        let dx = dix(&ix);
        let inv = inv_of(&ix, dx);
        let (u, v) = (c(nu, &ix), c(nv, &ix));
        let mut run = DlRun::new(false, Default::default());
        let lit = |run: &DlRun, l: XLit| match run.lits.lit(l, inv) {
            Made::Lit(l) => l,
            m => panic!("{l:?} is {m:?}"),
        };
        let xu = lit(&run, XLit::Eq(RTerm::X, u));
        let xv = lit(&run, XLit::Eq(RTerm::X, v));
        let uv = lit(&run, XLit::Eq(u, v));
        let RTerm::C(cu) = u else { unreachable!() };
        let x_fu = lit(&run, XLit::Eq(RTerm::X, RTerm::Fc(e, cu)));
        let (bu, ru, query_u) = (
            glit(&run, &ix, b, nu),
            glit(&run, &ix, r, nu),
            glit(&run, &ix, query, nu),
        );
        let order = Rooted {
            ix: &ix,
            lits: &run.lits,
            inv: &inv,
            ground_total: true,
            total_named: false,
        };
        let others = || {
            vec![
                Clause::new(vec![], vec![Lit::x(b)]),
                Clause::new(vec![], vec![Lit::x(TOP)]),
                Clause::new(vec![], vec![uv]),
                Clause::new(vec![], vec![bu]),
                Clause::new(vec![Lit::x(q)], vec![ru]),
                Clause::new(vec![Lit::x(r)], vec![xu]),
            ]
        };
        let unit_query = Clause::new(vec![], vec![Lit::x(query)]);
        let wide = [
            Clause::new(vec![Lit::x(p)], vec![Lit::x(query)]),
            Clause::new(vec![], vec![Lit::x(query), Lit::x(q)]),
        ];
        // the unit alone, the non-unit clauses alone, and the non-unit clauses before the
        // unit, which subsumes them
        // and a store with `x ≈ f(u)`, which the other order must scan for
        let stores: [Vec<Clause>; 4] = [
            [vec![unit_query.clone()], others()].concat(),
            [wide.to_vec(), others()].concat(),
            [wide.to_vec(), vec![unit_query.clone()], others()].concat(),
            [others(), vec![Clause::new(vec![Lit::x(p)], vec![x_fu])]].concat(),
        ];
        let premises = [
            Clause::new(vec![Lit::x(p)], vec![xu]),
            Clause::new(vec![], vec![xu, xv]),
            Clause::new(vec![Lit::x(q)], vec![xu, Lit::y(r)]),
            Clause::new(vec![Lit::x(q)], vec![Lit::x(b)]),
            Clause::new(vec![], vec![Lit::x(query)]),
        ];
        let contexts = [
            (false, Some(query)),
            (false, Some(TOP)),
            (false, None),
            (true, None),
        ];
        let mut rules = BTreeSet::new();
        let mut cases = 0;
        for (si, stored) in stores.iter().enumerate() {
            for (fact, stored_sel) in [(false, false), (true, false), (false, true)] {
                let mut st = State::default();
                for a in [query, b, TOP] {
                    st.subs.insert(a);
                }
                let x = ds(&mut st);
                x.given_fact = fact;
                let mut maxima = Vec::new();
                for clause in stored {
                    let i = x.store.clauses.len();
                    if x.store.add(clause.clone()).is_some() {
                        x.store.clauses[i].fact = fact;
                        x.store.clauses[i].sel = stored_sel;
                    }
                    while x.store.next(&ix, Some(&order), &mut maxima).is_some() {}
                }
                for (root, me) in contexts {
                    let eqs = Eqs {
                        ix: &ix,
                        dx,
                        root,
                        query: me,
                    };
                    for a in [query, b, TOP] {
                        let mut arms = Vec::new();
                        for full in [true, false] {
                            run.full_eq_scan = full;
                            let mut out = Stops::new(&run);
                            let mut found = Found::default();
                            let mut guard = Guard::new(&mut out);
                            let ok =
                                eqs.on_unit(&st, XLit::Atom(a, RTerm::X), &mut found, &mut guard);
                            drop(guard);
                            arms.push((ok, found.one_traced(), out.polls.get(), out.asked));
                        }
                        assert_eq!(arms[0], arms[1], "store {si}, unit {a}, query {me:?}");
                        rules.extend(arms[0].1.iter().map(|(_, rule)| *rule));
                    }
                    for prem in &premises {
                        let mut heads = Vec::new();
                        prem.maximal_rooted(&order, &mut heads);
                        assert!(!heads.is_empty());
                        for &l in &heads {
                            for sel in [false, true] {
                                let mut arms = Vec::new();
                                for full in [true, false] {
                                    run.full_eq_scan = full;
                                    let mut out = Stops::new(&run);
                                    let mut found = Found::default();
                                    let mut guard = Guard::new(&mut out);
                                    let ok = eqs.on_max(
                                        &st,
                                        l,
                                        &side(prem, l),
                                        &mut found,
                                        &mut guard,
                                        sel,
                                        false,
                                    );
                                    drop(guard);
                                    arms.push((ok, found.one_traced(), out.polls.get(), out.asked));
                                }
                                let case = format!(
                                    "store {si}, fact {fact}, stored sel {stored_sel}, root {root}, \
                                     query {me:?}, premise {prem:?}, max {l:?}, sel {sel}"
                                );
                                assert_eq!(arms[0], arms[1], "{case}");
                                let (ok, made, ..) = &arms[0];
                                assert!(ok, "{case}");
                                rules.extend(made.iter().map(|(_, rule)| *rule));
                                let shaped =
                                    |rule: &str| made.iter().filter(|m| m.1 == rule).count();
                                if me.is_none() {
                                    assert_eq!(shaped("eq:x>c") + shaped("eq:c>x"), 0, "{case}");
                                }
                                if me == Some(query)
                                    && si == 0
                                    && !fact
                                    && !stored_sel
                                    && !sel
                                    && l == xu
                                    && prem.body() == [Lit::x(p)]
                                {
                                    // the subsumer and the stored unit
                                    let expected = (vec![Lit::x(p)], vec![query_u]);
                                    let got: Vec<_> =
                                        made.iter().filter(|m| m.1 == "eq:x>c").collect();
                                    assert_eq!(got.len(), 2, "{case}: {made:?}");
                                    assert!(got.iter().all(|m| m.0 == expected), "{case}");
                                }
                                cases += 1;
                            }
                        }
                    }
                }
            }
        }
        assert!(cases > 200, "{cases} cases");
        for rule in ["eq:x>c", "eq:c>x", "factor", "eqinto:x>c", "eqinto:x>fc"] {
            assert!(rules.contains(rule), "{rule} in {rules:?}");
        }
        assert!(rules.iter().any(|r| r.starts_with("eqinto:")), "{rules:?}");
        run.full_eq_scan = false;
    }

    /// Item 1521, the other premise order: the equality `P(x) → x ≈ u` is stored first and
    /// the unit `Query(x)` or the clause `→ Query(x)` arrives later as the rewritten
    /// literal. The query's own unit is the one literal over x for which `into` keeps the
    /// scan of the stored equalities over x, and both arrivals make `P(x) → Query(u)`.
    #[test]
    fn eq_partner_lookup_keeps_the_late_unit_order() {
        use super::super::dl_eq::Eqs;

        let mut sig = Sig::new();
        let [query, p] = ["Query", "P"].map(|n| sig.class(n));
        let nu = sig.ind("u");
        let (ix, _) = probe_ix(sig);
        let dx = dix(&ix);
        let inv = inv_of(&ix, dx);
        let mut run = DlRun::new(false, Default::default());
        let Made::Lit(xu) = run.lits.lit(XLit::Eq(RTerm::X, c(nu, &ix)), inv) else {
            panic!("x ≈ u must be a literal");
        };
        let query_u = glit(&run, &ix, query, nu);
        let order = Rooted {
            ix: &ix,
            lits: &run.lits,
            inv: &inv,
            ground_total: true,
            total_named: false,
        };
        let eqs = Eqs {
            ix: &ix,
            dx,
            root: false,
            query: Some(query),
        };
        let mut st = State::default();
        let store = &mut ds(&mut st).store;
        assert!(store.add(Clause::new(vec![Lit::x(p)], vec![xu])).is_some());
        let mut maxima = Vec::new();
        assert!(store.next(&ix, Some(&order), &mut maxima).is_some());
        let unit_clause = Clause::new(vec![], vec![Lit::x(query)]);
        let expected = vec![((vec![Lit::x(p)], vec![query_u]), "eqinto:x>c")];
        for full in [true, false] {
            run.full_eq_scan = full;
            let mut out = Stops::new(&run);
            let mut found = Found::default();
            let mut guard = Guard::new(&mut out);
            assert!(eqs.on_unit(&st, XLit::Atom(query, RTerm::X), &mut found, &mut guard));
            assert!(eqs.on_max(
                &st,
                Lit::x(query),
                &side(&unit_clause, Lit::x(query)),
                &mut found,
                &mut guard,
                false,
                false,
            ));
            drop(guard);
            let made = found.one_traced();
            assert_eq!(
                made,
                [expected.clone(), expected.clone()].concat(),
                "full {full}"
            );
        }
    }

    /// Item 1521: the count of live clauses with a maximal `x ≈ f(u)` falls back to zero
    /// when the last of them dies, by backward subsumption or by `kill_head`, so `into` skips
    /// the stored equalities over x again. A second kill and a dead clause that a later
    /// subsumption meets again leave the count alone.
    #[test]
    fn retiring_the_last_successor_equality_over_x_restores_the_skip() {
        use super::super::dl_eq::Eqs;

        let mut sig = Sig::new();
        let [query, b, p, q] = ["Query", "B", "P", "Q"].map(|n| sig.class(n));
        let nu = sig.ind("u");
        let role = sig.role("s");
        let e = sig.some_h(role, b);
        let (ix, _) = probe_ix(sig);
        let dx = dix(&ix);
        let inv = inv_of(&ix, dx);
        let mut run = DlRun::new(false, Default::default());
        let RTerm::C(cu) = c(nu, &ix) else {
            unreachable!()
        };
        let Made::Lit(x_fu) = run.lits.lit(XLit::Eq(RTerm::X, RTerm::Fc(e, cu)), inv) else {
            panic!("x ≈ f(u) must be a literal");
        };
        let order = Rooted {
            ix: &ix,
            lits: &run.lits,
            inv: &inv,
            ground_total: true,
            total_named: false,
        };
        let eqs = Eqs {
            ix: &ix,
            dx,
            root: false,
            query: Some(query),
        };
        let held = |st: &State| {
            dl(st)
                .and_then(|d| d.store.terms.as_deref())
                .map_or(0, |t| t.x_succ_eqs)
        };
        for subsume in [true, false] {
            let mut st = State::default();
            let store = &mut ds(&mut st).store;
            let mut maxima = Vec::new();
            for body in [p, q] {
                let wide = Clause::new(vec![Lit::x(body)], vec![Lit::x(b), x_fu]);
                assert!(store.add(wide).is_some());
                assert!(store.next(&ix, Some(&order), &mut maxima).is_some());
                assert!(maxima.contains(&x_fu), "x ≈ f(u) is maximal in {maxima:?}");
            }
            assert_eq!(held(&st), 2, "subsume {subsume}");
            let store = &mut ds(&mut st).store;
            if subsume {
                // `P(x) → B(x)` retires the first, and `Q(x) → B(x)` the second
                assert!(
                    store
                        .add(Clause::new(vec![Lit::x(p)], vec![Lit::x(b)]))
                        .is_some()
                );
                assert_eq!(held(&st), 1);
                let store = &mut ds(&mut st).store;
                assert!(
                    store
                        .add(Clause::new(vec![Lit::x(q)], vec![Lit::x(b)]))
                        .is_some()
                );
            } else {
                store.kill_head(x_fu);
                store.kill_head(x_fu);
            }
            assert_eq!(held(&st), 0, "subsume {subsume}");
            // with the count at zero, a new atom over x reads no stored equality, and the
            // full scans agree that none of them rewrites it
            let atom = Clause::new(vec![Lit::x(q)], vec![Lit::x(b)]);
            let mut arms = Vec::new();
            for full in [true, false] {
                run.full_eq_scan = full;
                let mut out = Stops::new(&run);
                let mut found = Found::default();
                let mut guard = Guard::new(&mut out);
                assert!(eqs.on_max(
                    &st,
                    Lit::x(b),
                    &side(&atom, Lit::x(b)),
                    &mut found,
                    &mut guard,
                    false,
                    false,
                ));
                drop(guard);
                arms.push(found.one_traced());
            }
            assert_eq!(arms[0], arms[1]);
            assert!(arms[0].is_empty(), "{:?}", arms[0]);
        }
    }

    /// Item 1521 over whole saturations: with the lookup and with the full scans, every
    /// context holds the same clauses in the same order and the same subsumers, and the run
    /// derives the same number of conclusions. The ontologies have a query context below a
    /// singleton with root facts, a successor with a singleton clause, an enumeration of
    /// two individuals, which gives multi-maximal equality heads and Factor, and the
    /// query context of `owl:Thing` below a singleton.
    #[test]
    fn eq_partner_lookup_leaves_saturations_unchanged() {
        type Snapshot = Vec<(usize, Vec<(Vec<XLit>, Vec<XLit>)>, Vec<Ex>, bool)>;
        fn snapshot(d: &Done) -> Snapshot {
            (0..d.ctx.len())
                .filter_map(|i| {
                    let c = d.ctx[i].get()?;
                    let (mut subs, bottom) = {
                        let st = c.st.lock();
                        (st.subs.iter().copied().collect::<Vec<_>>(), st.bottom)
                    };
                    subs.sort_unstable();
                    Some((i, d.clauses_of(i as Ex), subs, bottom))
                })
                .collect()
        }
        type Seed = Box<dyn Fn(&Index) -> Vec<(Vec<XLit>, Vec<XLit>)>>;
        type Fixture = fn(&mut Sig) -> (Vec<Ex>, Ex, Seed);
        fn singleton(s: &mut Sig) -> (Vec<Ex>, Ex, Seed) {
            let no = s.ind("o");
            let [a, b] = ["A", "B"].map(|n| s.class(n));
            let f = s.it.fresh_class();
            s.sub(a, no);
            let seed = move |ix: &Index| {
                let o = c(no, ix);
                vec![
                    (vec![], vec![XLit::Atom(b, o)]),
                    (vec![], vec![XLit::Atom(f, o)]),
                ]
            };
            (vec![ROOT], a, Box::new(seed))
        }
        fn successor(s: &mut Sig) -> (Vec<Ex>, Ex, Seed) {
            let no = s.ind("o");
            let [a, b, cc, g] = ["A", "B", "C", "G"].map(|n| s.class(n));
            let r = s.role("r");
            let e = s.some_h(r, b);
            s.dl.clauses.push((vec![a], vec![e, cc]));
            s.dl.clauses.push((vec![b], vec![no]));
            s.sub(b, g);
            (vec![], a, Box::new(|_: &Index| Vec::new()))
        }
        fn enumeration(s: &mut Sig) -> (Vec<Ex>, Ex, Seed) {
            let [o1, o2] = ["o1", "o2"].map(|n| s.ind(n));
            let [a, b1, b2, cc, d] = ["A", "B1", "B2", "C", "D"].map(|n| s.class(n));
            s.dl.clauses.push((vec![a], vec![o1, o2]));
            s.sub(b1, a);
            s.sub(b2, a);
            s.sub(b1, cc);
            let seed = move |ix: &Index| {
                vec![
                    (vec![], vec![XLit::Atom(cc, c(o1, ix))]),
                    (vec![], vec![XLit::Atom(d, c(o2, ix))]),
                ]
            };
            (vec![ROOT], a, Box::new(seed))
        }
        fn thing(s: &mut Sig) -> (Vec<Ex>, Ex, Seed) {
            let no = s.ind("o");
            let b = s.class("B");
            s.dl.clauses.push((vec![TOP], vec![no]));
            let seed = move |ix: &Index| vec![(vec![], vec![XLit::Atom(b, c(no, ix))])];
            (vec![ROOT], TOP, Box::new(seed))
        }
        let fixtures: [(&str, Fixture); 4] = [
            ("singleton", singleton),
            ("successor", successor),
            ("enumeration", enumeration),
            ("thing", thing),
        ];
        for (name, fixture) in fixtures {
            let arms: Vec<_> = [true, false]
                .map(|full| {
                    let mut s = Sig::new();
                    let (before, at, seed) = fixture(&mut s);
                    let mut run = DlRun::new(false, Default::default());
                    run.full_eq_scan = full;
                    let d = saturate_after_with_run(s, &before, Some(at), run, |ix, _| seed(ix));
                    (snapshot(&d), d.run.work())
                })
                .into();
            assert_eq!(arms[0], arms[1], "{name}");
            assert!(arms[0].1 > 0, "{name} derived nothing");
        }
    }

    #[test]
    fn a_root_fact_of_a_named_class_is_rewritten_back_over_x_in_a_query_context() {
        // A ⊑ {o}, and the root holds B(o) and F(o) for a fresh F: A's context takes both
        // and rewrites B(o) to the unit B(x) with o ↦ x. With the blocking, the fresh atom
        // stays over o, since only a named-class atom is rewritten back.
        let mut s = Sig::new();
        let no = s.ind("o");
        let [a, b] = ["A", "B"].map(|n| s.class(n));
        let f = s.it.fresh_class();
        s.sub(a, no);
        let d = saturate_after(s, &[ROOT], Some(a), |ix, _| {
            let o = c(no, ix);
            vec![
                (vec![], vec![XLit::Atom(b, o)]),
                (vec![], vec![XLit::Atom(f, o)]),
            ]
        });
        let o = c(no, &d.ix);
        assert!(d.has(&[XLit::Atom(a, o)]), "A(o)");
        assert!(d.has(&[XLit::Atom(b, o)]), "B(o) reached A's context");
        assert!(d.has(&[XLit::Atom(f, o)]), "F(o) reached A's context");
        assert!(d.subs(b), "B(x)");
        assert!(!d.subs(f));
    }

    #[test]
    fn a_hypothetical_successor_rewrites_nothing_with_an_equality_to_a_constant() {
        // A ⊑ ∃r.B ⊔ C, B ⊑ {o} as a clause, B ⊑ G: the hypothetical successor of ∃r.B
        // holds the marker B(x) → B(x), B(x) → x ≈ o and B(x) → G(x). With the blocking,
        // x ≈ o rewrites nothing there, since the successor is no query context; without
        // it, B(x) → G(o) and B(x) → B(o) follow. A told B ⊑ {o} would name o in place
        // of the successor (item 822), so the singleton is a clause here.
        let mut s = Sig::new();
        let no = s.ind("o");
        let [a, b, cc, g] = ["A", "B", "C", "G"].map(|n| s.class(n));
        let r = s.role("r");
        let e = s.some_h(r, b);
        s.dl.clauses.push((vec![a], vec![e, cc]));
        s.dl.clauses.push((vec![b], vec![no]));
        s.sub(b, g);
        let d = saturate_at(s, Some(a));
        let h = dix(&d.ix).hyp[&e];
        let o = c(no, &d.ix);
        let cs = d.clauses_of(h);
        let bx = XLit::Atom(b, RTerm::X);
        let has = |head: XLit| {
            cs.iter()
                .any(|(bd, hd)| bd == &vec![bx] && hd == &vec![head])
        };
        assert!(has(XLit::Eq(RTerm::X, o)), "B(x) → x ≈ o in {cs:?}");
        assert!(has(XLit::Atom(g, RTerm::X)), "B(x) → G(x)");
        let ground = has(XLit::Atom(g, o)) || has(XLit::Atom(b, o));
        assert!(!ground, "{cs:?}");
    }

    #[test]
    fn a_restriction_into_a_singleton_names_its_constant_whichever_comes_first() {
        // A ⊑ ∀r.C, A ⊑ B, B ⊑ ∃r.{o}, and D ⊑ ∃r.{o} ⊔ E with D ⊑ ∀r.C: A's context
        // holds the restriction as a unit after its universal, D's in a clause, and each
        // holds r(x, o) and C(o) and no literal over the restriction's successor term
        // (item 822)
        for named in ["A", "D"] {
            let mut s = Sig::new();
            let no = s.ind("o");
            let [a, b, cc, dd, ee] = ["A", "B", "C", "D", "E"].map(|n| s.class(n));
            let r = s.role("r");
            let e = s.some_h(r, no);
            let all = s.all(r, cc);
            s.sub(a, all);
            s.sub(a, b);
            s.sub(b, e);
            s.sub(dd, all);
            s.dl.clauses.push((vec![dd], vec![e, ee]));
            let at = if named == "A" { a } else { dd };
            let d = saturate_at(s, Some(at));
            let o = c(no, &d.ix);
            let cs = d.clauses_of(at);
            let over_f = cs
                .iter()
                .flat_map(|(bd, hd)| bd.iter().chain(hd))
                .any(|&l| {
                    let (ts, n) = super::super::dl_clause::terms_of(l);
                    ts[..n]
                        .iter()
                        .any(|t| matches!(t, RTerm::Fx(f) | RTerm::Fc(f, _) if *f == e))
                });
            assert!(!over_f, "{named}: a literal over f(x) in {cs:?}");
            let head = |l: XLit| cs.iter().any(|(_, hd)| hd.contains(&l));
            let rxo = XLit::Role(r, RTerm::X, o).canon(inv_of(&d.ix, dix(&d.ix)));
            assert!(head(rxo), "{named}: r(x, o) in {cs:?}");
            assert!(head(XLit::Atom(cc, o)), "{named}: C(o) in {cs:?}");
        }
    }

    #[test]
    fn a_clause_over_x_is_rewritten_at_each_maximal_atom() {
        // A ⊑ {o} and ⊤ → B(x) ∨ C(x): in A's context x ≈ o rewrites each of the two
        // incomparable atoms, and then the other, to B(o) ∨ C(o)
        let mut s = Sig::new();
        let no = s.ind("o");
        let [a, b, cc] = ["A", "B", "C"].map(|n| s.class(n));
        s.sub(a, no);
        s.dl.clauses.push((vec![], vec![b, cc]));
        let d = saturate_at(s, Some(a));
        let o = c(no, &d.ix);
        assert!(d.has(&[XLit::Atom(b, RTerm::X), XLit::Atom(cc, RTerm::X)]));
        assert!(d.has(&[XLit::Atom(b, o), XLit::Atom(cc, o)]));
    }

    #[test]
    fn mixed_universal_postings_preserve_both_conditional_premises() {
        let mut sig = Sig::new();
        let n = sig.ind("o");
        let [b, g, h, side] = ["B", "G", "H", "Side"].map(|n| sig.class(n));
        let (r, ri) = sig.role_with_inv("r");
        let sup = sig.role("s");
        let other = sig.role("t");
        sig.role_sub(r, sup);
        let holder = sig.all(sup, b);
        let (ix, _) = probe_ix(sig);
        let dx = dix(&ix);
        let inv = inv_of(&ix, dx);
        let o = c(n, &ix);
        let RTerm::C(u) = o else { unreachable!() };
        for role_first in [true, false] {
            let run = DlRun::new(false, Default::default());
            let mut out = Stops::new(&run);
            let role = match lit(&ix, &out, XLit::Role(ri, o, RTerm::X)) {
                Made::Lit(l) => l,
                _ => unreachable!(),
            };
            let result = atom(&ix, &out, b, u);
            let (stored, first, last) = if role_first {
                (role, g, h)
            } else {
                (Lit::x(holder), h, g)
            };
            let mut st = State::default();
            let order = Rooted {
                ix: &ix,
                lits: &run.lits,
                inv: &inv,
                ground_total: true,
                total_named: false,
            };
            let store = &mut ds(&mut st).store;
            store.add(Clause::new(vec![Lit::x(first)], vec![stored]));
            let mut maxima = Vec::new();
            let id = store.next(&ix, Some(&order), &mut maxima).unwrap();
            index_consts(&ix, ds(&mut st), &maxima, id, &mut out);
            let prem = (vec![Lit::x(last)], vec![Lit::x(side)]);
            for retired in [false, true] {
                ds(&mut st).store.clauses[id as usize].set_dead_for_test(retired);
                let mut found = Found::default();
                let mut guard = Guard::new(&mut out);
                if role_first {
                    assert!(univ_from_x(&ix, &st, holder, &prem, &mut found, &mut guard));
                } else {
                    assert!(univ_to_const(
                        &ix, &st, &mut guard, other, u, &prem, &mut found
                    ));
                    assert!(found.one_sides().is_empty());
                    assert!(univ_to_const(&ix, &st, &mut guard, r, u, &prem, &mut found));
                }
                let sides = found.one_sides();
                if retired {
                    assert!(sides.is_empty());
                } else {
                    assert_eq!(sides.len(), 1);
                    assert_eq!(sides[0].0.len(), 2);
                    assert!(sides[0].0.contains(&Lit::x(g)) && sides[0].0.contains(&Lit::x(h)));
                    assert_eq!(sides[0].1.len(), 2);
                    assert!(sides[0].1.contains(&result) && sides[0].1.contains(&Lit::x(side)));
                }
            }
        }
    }

    #[test]
    fn sparse_universal_holders_probe_only_the_context() {
        use super::super::dl_rules::meter_probe;
        let mut sig = Sig::new();
        let n = sig.ind("o");
        let r = sig.role("r");
        let filler = sig.class("F");
        let holder = sig.all(r, filler);
        for i in 0..512 {
            let other = sig.class(&format!("Other{i}"));
            sig.all(r, other);
        }
        let (ix, _) = probe_ix(sig);
        let RTerm::C(u) = c(n, &ix) else {
            unreachable!()
        };
        let run = DlRun::new(false, Default::default());
        let mut out = Stops::new(&run);
        let result = atom(&ix, &out, filler, u);
        let mut st = State::default();
        st.subs.insert(holder);
        let mut found = Found::default();
        let prem = (vec![], vec![]);
        meter_probe::take();
        assert!(univ_to_const(
            &ix,
            &st,
            &mut Guard::new(&mut out),
            r,
            u,
            &prem,
            &mut found
        ));
        let reads = meter_probe::take().0;
        assert!(reads < 32, "sparse context visited {reads} rows");
        assert_eq!(found.one_sides(), vec![(vec![], vec![result])]);
    }

    #[test]
    fn a_universal_meets_a_role_atom_between_constants_from_either_end() {
        // ⊤ → r(a, b), ⊤ → (∀r.B)(a), ⊤ → (∀r⁻.C)(b): B(b) and C(a), in both arrival
        // orders of the role atom and the universal
        for role_first in [true, false] {
            let mut s = Sig::new();
            let na = s.ind("a");
            let nb = s.ind("b");
            let [b, cc] = ["B", "C"].map(|n| s.class(n));
            let r = s.role("r");
            let ri = s.it.role(RoleName::Inverse(ObjectProperty::new("urn:t:r")));
            let all_b = s.all(r, b);
            let all_c = s.all(ri, cc);
            let d = saturate_seeded(s, None, |ix, _| {
                let (ua, ub) = (c(na, ix), c(nb, ix));
                let role = (vec![], vec![XLit::Role(r, ua, ub)]);
                let alls = [
                    (vec![], vec![XLit::Atom(all_b, ua)]),
                    (vec![], vec![XLit::Atom(all_c, ub)]),
                ];
                let mut v = Vec::new();
                if role_first {
                    v.push(role.clone());
                }
                v.extend(alls);
                if !role_first {
                    v.push(role);
                }
                v
            });
            let (ua, ub) = (c(na, &d.ix), c(nb, &d.ix));
            assert!(d.has(&[XLit::Atom(b, ub)]), "B(b), role first {role_first}");
            assert!(
                d.has(&[XLit::Atom(cc, ua)]),
                "C(a), role first {role_first}"
            );
        }
    }

    #[test]
    fn lazy_data_conflicts_keep_guards_and_replay_distinct_occurrences() {
        for reverse in [true, false] {
            let mut sig = Sig::new();
            let z = sig.class("Context");
            let [g, h, i, a, b, c] = ["G", "H", "I", "A", "B", "C"].map(|s| sig.class(s));
            let [p, q] = [0, 1].map(|id| sig.it.node(Node::DtAtom(id)));
            sig.dl.theory = Some(super::super::dl_data::Theory::test_points(
                &sig.it.nodes,
                [p, q],
                None,
            ));
            let done = saturate_at(sig, Some(z));
            let x = |a| XLit::Atom(a, RTerm::X);
            let mut inputs = [(g, p, a), (h, q, b), (i, p, c)];
            if reverse {
                inputs.reverse();
            }
            for (guard, point, other) in inputs {
                done.add_last(&[x(guard)], &[x(point), x(other)]);
            }
            let clauses = done.clauses();
            for (guard, other) in [(g, a), (i, c)] {
                assert!(
                    clauses.iter().any(|(body, head)| body.len() == 2
                        && body.contains(&x(guard))
                        && body.contains(&x(h))
                        && head.len() == 2
                        && head.contains(&x(other))
                        && head.contains(&x(b))),
                    "{reverse}: {clauses:?}"
                );
            }
            assert!(!done.bottom());
        }
    }

    #[test]
    fn irreflexive_mixed_clash_preserves_both_guards_and_residual_heads() {
        for equality_first in [true, false] {
            for reverse in [true, false] {
                for matches in [true, false] {
                    let mut s = Sig::new();
                    let [na, nb] = ["a", "b"].map(|name| s.ind(name));
                    let [g, h, a, b, z] = ["G", "H", "A", "B", "Z"].map(|name| s.class(name));
                    let r = s.role("r");
                    s.dl.irreflexive.push(r);
                    let clauses = probe_flush(
                        s,
                        |_| z,
                        |ix, _| {
                            let x = RTerm::X;
                            let u = c(na, ix);
                            let v = if matches { u } else { c(nb, ix) };
                            let (left, right) = if reverse { (v, x) } else { (x, v) };
                            let mut clauses = vec![
                                (
                                    vec![XLit::Atom(g, x)],
                                    vec![XLit::Eq(x, u), XLit::Atom(a, x)],
                                ),
                                (
                                    vec![XLit::Atom(h, x)],
                                    vec![XLit::Role(r, left, right), XLit::Atom(b, x)],
                                ),
                            ];
                            if !equality_first {
                                clauses.reverse();
                            }
                            clauses
                        },
                    );
                    let got = clauses.iter().any(|(body, head)| {
                        let x = RTerm::X;
                        body.len() == 2
                            && body.contains(&XLit::Atom(g, x))
                            && body.contains(&XLit::Atom(h, x))
                            && head.len() == 2
                            && head.contains(&XLit::Atom(a, x))
                            && head.contains(&XLit::Atom(b, x))
                    });
                    assert_eq!(got, matches, "{equality_first} {reverse}: {clauses:?}");
                }
            }
        }
    }

    #[test]
    fn irreflexive_loops_simplify_both_derive_paths_before_maximality() {
        let mut s = Sig::new();
        let na = s.ind("a");
        let [a, b, c0] = ["A", "B", "C"].map(|name| s.class(name));
        let r = s.role("r");
        let e = s.some_h(r, c0);
        s.dl.irreflexive.push(r);
        let (ix, _) = probe_ix(s);
        let run = DlRun::new(false, Default::default());
        let inv = inv_of(&ix, dix(&ix));
        let l = |v| match run.lits.lit(v, inv) {
            Made::Lit(l) => l,
            _ => panic!("a literal"),
        };
        let RTerm::C(u) = c(na, &ix) else {
            unreachable!();
        };
        let f = RTerm::Fc(e, u);
        let a = l(XLit::Atom(a, f));
        let b = l(XLit::Atom(b, RTerm::C(u)));
        let loop_lit = l(XLit::Role(r, RTerm::C(u), RTerm::C(u)));
        let successor_loop = l(XLit::Role(r, f, f));
        let order = super::super::dl_clause::Rooted {
            ix: &ix,
            lits: &run.lits,
            inv: &inv,
            ground_total: false,
            total_named: false,
        };
        let clause = Clause::new(vec![b], vec![a, loop_lit]);
        let mut max = Vec::new();
        clause.maximal_rooted(&order, &mut max);
        assert_eq!(max, vec![a]);
        for root in [false, true] {
            let mut out = Probe {
                run: &run,
                sent: Vec::new(),
                mine: Vec::new(),
            };
            let mut st = State::default();
            let derive = |st: &mut State, out: &mut Probe<'_>, side| {
                if root {
                    super::derive(&ix, st, side, out);
                } else {
                    super::super::dl_rules::derive(&ix, st, side, out);
                }
            };
            for loop_lit in [loop_lit, successor_loop] {
                derive(&mut st, &mut out, (vec![loop_lit], vec![a]));
                assert!(dl(&st).is_none());
            }
            let head = vec![a, loop_lit, successor_loop];
            derive(&mut st, &mut out, (vec![b], head));
            let store = &dl(&st).unwrap().store;
            assert_eq!(store.clauses.len(), 1);
            assert_eq!(store.clauses[0].c.body(), &[b]);
            assert_eq!(store.clauses[0].c.head(), &[a]);
        }
    }

    #[test]
    fn simplifying_a_wide_irreflexive_head_polls_before_storage() {
        let mut s = Sig::new();
        let na = s.ind("a");
        let r = s.role("r");
        s.dl.irreflexive.push(r);
        let (ix, _) = probe_ix(s);
        let run = DlRun::new(false, Default::default());
        let a = c(na, &ix);
        let Made::Lit(l) = run.lits.lit(XLit::Role(r, a, a), inv_of(&ix, dix(&ix))) else {
            unreachable!();
        };
        let mut out = Stops::new(&run);
        out.refuse = true;
        let mut st = State::default();
        super::derive(&ix, &mut st, (vec![], vec![l; 2 * METER_CHECK]), &mut out);
        assert_eq!(out.polls.get(), 1);
        assert!(st.interrupted && dl(&st).is_none());
    }

    #[test]
    fn a_constant_successor_equality_closes_an_irreflexive_loop_with_sharing() {
        for equality_first in [false, true] {
            let mut s = Sig::new();
            let na = s.ind("a");
            let c0 = s.class("C");
            let r = s.role("r");
            let e = s.some_h(r, c0);
            s.dl.irreflexive.push(r);
            let run = DlRun::new(false, Default::default()).with_shared_facts(true);
            let done = saturate_after_with_run(s, &[], None, run, |ix, _| {
                let a = c(na, ix);
                let RTerm::C(u) = a else { unreachable!() };
                let f = RTerm::Fc(e, u);
                let mut clauses = vec![
                    (vec![], vec![XLit::Role(r, a, f)]),
                    (vec![], vec![XLit::Eq(f, a)]),
                ];
                if equality_first {
                    clauses.reverse();
                }
                clauses
            });
            assert!(done.bottom(), "equality first {equality_first}");
        }
    }

    #[test]
    fn irreflexivity_meets_an_implicit_successor_edge_in_either_order() {
        use super::super::dl_rules as rules;

        for equality_first in [true, false] {
            let mut s = Sig::new();
            let a = s.class("A");
            let b = s.class("B");
            let r = s.role("r");
            let e = s.some_h(r, b);
            s.dl.irreflexive.push(r);
            let (ix, _) = probe_ix(s);
            let run = DlRun::new(false, Default::default());
            let mut out = Probe {
                run: &run,
                sent: Vec::new(),
                mine: Vec::new(),
            };
            let mut st = State {
                init: true,
                ..State::default()
            };
            let inv = inv_of(&ix, dix(&ix));
            let Made::Lit(eq) = run.lits.lit(XLit::Eq(RTerm::Fx(e), RTerm::X), inv) else {
                unreachable!();
            };
            let add_equality = |st: &mut State, out: &mut Probe<'_>| {
                rules::derive(&ix, st, (vec![], vec![eq]), out);
                rules::flush(&ix, a, st, out, 100);
            };
            let add_unit = |st: &mut State, out: &mut Probe<'_>| {
                assert!(st.subs.insert(e));
                rules::sub(&ix, a, st, e, out);
            };
            if equality_first {
                add_equality(&mut st, &mut out);
                add_unit(&mut st, &mut out);
            } else {
                add_unit(&mut st, &mut out);
                add_equality(&mut st, &mut out);
            }
            assert!(out.mine.iter().any(|c| matches!(c, Concl::Sub(BOTTOM))));
        }
    }

    #[test]
    fn a_guarded_predecessor_equality_closes_ordinary_and_rooted_successor_edges() {
        for ground in [false, true] {
            let mut s = Sig::new();
            let na = s.ind("a");
            let [a, b] = ["A", "B"].map(|name| s.class(name));
            let r = s.role("r");
            let e = s.some_h(r, b);
            s.dl.irreflexive.push(r);
            let (successor, predecessor) = if ground {
                s.sub(na, e);
                (s.dl.hyp[&e], None)
            } else {
                s.sub(a, e);
                (b, Some(a))
            };
            let done = saturate_after(s, &[successor], predecessor, |_, _| {
                vec![(
                    vec![XLit::Atom(b, RTerm::X)],
                    vec![XLit::Eq(RTerm::X, RTerm::Y)],
                )]
            });
            assert!(done.bottom(), "ground {ground}: {:?}", done.clauses());
        }
    }

    #[test]
    fn disjoint_roles_clash_between_constants() {
        // ⊤ → r(a, b), ⊤ → s(b, a)... with s⁻ below t, r and t disjoint
        let mut s = Sig::new();
        let na = s.ind("a");
        let nb = s.ind("b");
        let r = s.role("r");
        let t = s.role("t");
        s.dl.rdis
            .push(crate::classify::index::role_disjoint_pair(r, t));
        let d = saturate_seeded(s, None, |ix, _| {
            let (ua, ub) = (c(na, ix), c(nb, ix));
            vec![
                (vec![], vec![XLit::Role(r, ua, ub)]),
                (vec![], vec![XLit::Role(t, ua, ub)]),
            ]
        });
        assert!(d.bottom());
    }

    #[test]
    fn a_successor_in_a_singleton_sends_its_equality_and_ground_facts_back() {
        // A ⊑ ∃r.B, B ⊑ {o}, B ⊑ G: B's context has x ≈ o and G(o), and A's context
        // gets f(x) ≈ o and G(o), and through Eq r(x, o). The singleton is a clause, since
        // a told B ⊑ {o} names o in place of the successor (item 822).
        let mut s = Sig::new();
        let no = s.ind("o");
        let [a, b, g] = ["A", "B", "G"].map(|n| s.class(n));
        let r = s.role("r");
        let e = s.some(r, b);
        s.sub(a, e);
        s.dl.clauses.push((vec![b], vec![no]));
        s.sub(b, g);
        let d = saturate_at(s, Some(a));
        let o = c(no, &d.ix);
        assert!(d.has(&[XLit::Eq(RTerm::Fx(e), o)]), "f(x) ≈ o");
        assert!(d.has(&[XLit::Atom(g, o)]), "G(o)");
        assert!(d.has(&[XLit::Role(r, RTerm::X, o)]), "r(x, o)");
    }

    #[test]
    fn a_conditional_ground_fact_keeps_its_condition_through_pred() {
        // A ⊑ ∃r.B, B ⊑ C ⊔ {o}, B ⊑ G: G(o) holds only when B's instance is o, so A's
        // context has no G(o) alone. With {o} ⊑ G in place of B ⊑ G, G(o) would hold in
        // every model, and the root would give it to A's context.
        let mut s = Sig::new();
        let no = s.ind("o");
        let [a, b, cc, g] = ["A", "B", "C", "G"].map(|n| s.class(n));
        let r = s.role("r");
        let e = s.some(r, b);
        s.sub(a, e);
        s.dl.clauses.push((vec![b], vec![cc, no]));
        s.sub(b, g);
        let d = saturate_at(s, Some(a));
        let o = c(no, &d.ix);
        assert!(!d.has(&[XLit::Atom(g, o)]));
        assert!(!d.has(&[XLit::Eq(RTerm::Fx(e), o)]));
        assert!(!d.bottom());
    }

    #[test]
    fn factor_takes_two_equalities_of_y() {
        // ⊤ → y ≈ a ∨ y ≈ b, b above a: a ≉ b ∨ y ≈ b
        let mut s = Sig::new();
        let na = s.ind("a");
        let nb = s.ind("b");
        let d = saturate_seeded(s, None, |ix, _| {
            let (ua, ub) = (c(na, ix), c(nb, ix));
            vec![(vec![], vec![XLit::Eq(RTerm::Y, ua), XLit::Eq(RTerm::Y, ub)])]
        });
        let (ua, ub) = (c(na, &d.ix), c(nb, &d.ix));
        let (lo, hi) = (ua.min(ub), ua.max(ub));
        assert!(d.has(&[XLit::Ne(lo, hi), XLit::Eq(RTerm::Y, hi)]));
    }

    #[test]
    fn the_index_by_term_is_counted_from_its_first_allocation() {
        let mut st = super::super::dl_clause::Store::default();
        let mut s = Sig::new();
        let _ = s.ind("a");
        let ix = Index::build(&s.ax, &mut s.it, None, &|| false).unwrap();
        let lits = super::super::dl_clause::Lits::default();
        let inv = |_: Role| None;
        let o = Rooted {
            ix: &ix,
            lits: &lits,
            inv: &inv,
            ground_total: false,
            total_named: false,
        };
        let Made::Lit(l) = lits.lit(XLit::Atom(TOP, RTerm::C(0)), inv) else {
            unreachable!()
        };
        st.add(Clause::new(Vec::new(), vec![l]));
        let before = st.bytes();
        let added = st.take_grown();
        let mut max = Vec::new();
        st.next(&ix, Some(&o), &mut max);
        let grown = st.take_grown();
        assert!(added == 0);
        assert!(grown >= std::mem::size_of::<super::super::dl_clause::ByTerm>());
        assert!(
            st.bytes() - before <= grown,
            "growth {grown} covers {}",
            st.bytes() - before
        );
    }

    #[test]
    fn a_predecessor_that_comes_later_gets_the_clauses_with_maxima() {
        // B ⊑ {o}, B ⊑ G, A ⊑ ∃r.B, with B's context saturated before A reaches it, and
        // the singleton a clause, as above
        let mut s = Sig::new();
        let no = s.ind("o");
        let [a, b, g] = ["A", "B", "G"].map(|n| s.class(n));
        let r = s.role("r");
        let e = s.some(r, b);
        s.sub(a, e);
        s.dl.clauses.push((vec![b], vec![no]));
        s.sub(b, g);
        let d = saturate_after(s, &[b], Some(a), |_, _| Vec::new());
        let o = c(no, &d.ix);
        assert!(d.has(&[XLit::Eq(RTerm::Fx(e), o)]), "f(x) ≈ o");
        assert!(d.has(&[XLit::Atom(g, o)]), "G(o)");
    }

    #[test]
    fn only_predecessor_triggers_go_to_the_predecessor() {
        let mut s = Sig::new();
        let na = s.ind("a");
        let nb = s.ind("b");
        let bb = s.class("B");
        let r = s.role("r");
        let root = s.it.fresh_class();
        s.dl.root = Some(root);
        s.ax.dl = Some(Box::new(std::mem::take(&mut s.dl)));
        let ix = Index::build(&s.ax, &mut s.it, None, &|| false).unwrap();
        let dx = dix(&ix);
        let lits = super::super::dl_clause::Lits::default();
        let inv = inv_of(&ix, dx);
        let (ua, ub) = (c(na, &ix), c(nb, &ix));
        let l = |v: XLit| match lits.lit(v, inv) {
            Made::Lit(l) => l,
            _ => panic!(),
        };
        let ready = |h: Vec<XLit>| {
            super::super::dl_rules::pred_ready(
                &ix,
                dx,
                &lits,
                &Clause::new(Vec::new(), h.into_iter().map(l).collect()),
            )
        };
        assert!(ready(vec![XLit::Atom(bb, RTerm::Y)]));
        assert!(ready(vec![XLit::Atom(bb, ua)]));
        assert!(ready(vec![XLit::Role(r, ua, ub)]));
        assert!(ready(vec![XLit::Eq(RTerm::X, ua)]));
        assert!(ready(vec![XLit::Eq(RTerm::Y, ua)]));
        assert!(ready(vec![XLit::Eq(RTerm::X, RTerm::Y)]));
        assert!(ready(vec![XLit::Eq(ua, ub)]));
        assert!(!ready(vec![XLit::Role(r, RTerm::Y, ua)]));
        assert!(!ready(vec![XLit::Role(r, ua, RTerm::Y)]));
        assert!(ready(vec![XLit::Role(r, RTerm::Y, RTerm::Y)]));
        assert!(!ready(vec![XLit::Ne(RTerm::Y, ua)]));
        // a ground literal goes whatever its form
        assert!(ready(vec![XLit::Ne(ua, ub)]));
        // a role atom between x and a constant goes, and only the root takes it
        assert!(ready(vec![XLit::Role(r, RTerm::X, ua)]));
        assert!(!ready(vec![XLit::Atom(bb, RTerm::X)]));
    }

    #[test]
    fn a_later_predecessor_replays_no_clause_outside_the_triggers() {
        // A mixed role over the predecessor and a constant is outside the triggers.
        let mut s = Sig::new();
        let o = s.ind("o");
        let [a, b] = ["A", "B"].map(|n| s.class(n));
        let r = s.role("r");
        let t = s.role("s");
        let e = s.some(r, b);
        s.sub(a, e);
        let d = saturate_after(s, &[b], Some(a), |ix, _| {
            vec![(vec![], vec![XLit::Role(t, RTerm::Y, c(o, ix))])]
        });
        let image = XLit::Role(t, RTerm::X, c(o, &d.ix));
        assert!(!d.has(&[image]));
        assert!(!d.clauses().iter().any(|(_, h)| h.contains(&image)));
    }

    #[test]
    fn a_fact_of_an_equal_constant_reaches_a_context_in_the_singleton() {
        // {p} ⊑ {o}, {p} ⊑ C, A ⊑ {o}: A ⊑ C, whichever constant is greater and whichever
        // of the root and A's context saturates first
        for (o_first, root_first) in [(true, true), (true, false), (false, true), (false, false)] {
            let mut s = Sig::new();
            let (no, np) = if o_first {
                let o = s.ind("o");
                (o, s.ind("p"))
            } else {
                let p = s.ind("p");
                (s.ind("o"), p)
            };
            let [a, cc] = ["A", "C"].map(|n| s.class(n));
            s.sub(np, no);
            s.sub(np, cc);
            s.sub(a, no);
            let before: &[Ex] = if root_first { &[ROOT] } else { &[] };
            let d = saturate_after(s, before, Some(a), |_, _| Vec::new());
            assert!(
                d.subs(cc),
                "A ⊑ C, o first {o_first}, root first {root_first}"
            );
            assert!(!d.bottom());
        }
    }

    #[test]
    fn a_root_clause_over_y_returns_to_the_context_with_the_edge() {
        // A ⊑ ∃r.{o}, {p} ⊑ {o}, {p} ⊑ ∀r⁻.B: A's context has r(x, o), the root the marker
        // r(y, o) and r(y, o) → B(y), and A ⊑ B, in every order
        for (o_first, root_first) in [(true, true), (true, false), (false, true), (false, false)] {
            let mut s = Sig::new();
            let (no, np) = if o_first {
                let o = s.ind("o");
                (o, s.ind("p"))
            } else {
                let p = s.ind("p");
                (s.ind("o"), p)
            };
            let [a, b] = ["A", "B"].map(|n| s.class(n));
            let r = s.role("r");
            let ri = s.it.role(RoleName::Inverse(ObjectProperty::new("urn:t:r")));
            let e = s.some(r, no);
            let all = s.all(ri, b);
            s.sub(a, e);
            s.sub(np, no);
            s.sub(np, all);
            let before: &[Ex] = if root_first { &[ROOT] } else { &[] };
            let d = saturate_after(s, before, Some(a), |_, _| Vec::new());
            assert!(
                d.subs(b),
                "A ⊑ B, o first {o_first}, root first {root_first}"
            );
        }
    }

    #[test]
    fn join_resolves_a_ground_atom_in_either_arrival_order() {
        // the Horn clause first: ⊤ → B(o) with B(o) → C(o) ∨ D(o), and B(o) → C(o) with
        // ⊤ → B(o) ∨ E(o)
        for head_first in [true, false] {
            let mut s = Sig::new();
            let no = s.ind("o");
            // E before B, so that B(o) is maximal beside E(o) under the shared ground order
            let [ee, b, cc, dd] = ["E", "B", "C", "D"].map(|n| s.class(n));
            let d = saturate_seeded(s, None, |ix, _| {
                let o = c(no, ix);
                let at = |a: Ex| XLit::Atom(a, o);
                if head_first {
                    vec![(vec![], vec![at(b)]), (vec![at(b)], vec![at(cc), at(dd)])]
                } else {
                    vec![(vec![], vec![at(b), at(ee)]), (vec![at(b)], vec![at(cc)])]
                }
            });
            let o = c(no, &d.ix);
            let at = |a: Ex| XLit::Atom(a, o);
            if head_first {
                assert!(d.has(&[at(cc), at(dd)]));
            } else {
                assert!(d.has(&[at(cc), at(ee)]));
            }
        }
    }

    #[test]
    fn the_root_s_bottom_reaches_a_context_with_an_edge() {
        // {p} ⊑ {o}, {p} ⊑ C, {o} and C disjoint: the ontology is inconsistent, and
        // A ⊑ {q}, which reaches the root by q, is unsatisfiable
        for root_first in [true, false] {
            let mut s = Sig::new();
            let no = s.ind("o");
            let np = s.ind("p");
            let nq = s.ind("q");
            let [a, cc] = ["A", "C"].map(|n| s.class(n));
            s.sub(np, no);
            s.sub(np, cc);
            s.ax.disjoint.push(vec![no, cc]);
            s.sub(a, nq);
            let before: &[Ex] = if root_first { &[ROOT] } else { &[] };
            let d = saturate_after(s, before, Some(a), |_, _| Vec::new());
            assert!(d.bottom(), "root first {root_first}");
        }
    }

    #[test]
    fn root_clauses_meet_the_cases_of_a_disjunction() {
        // A ⊑ D ⊔ E, D ⊑ ∃r.{o}, E ⊑ ∃s.{o}, {p} ⊑ {o}, {p} ⊑ ∀r⁻.B ⊓ ∀s⁻.B: A ⊑ B, which
        // takes the root's clauses r(y, o) → B(y) and s(y, o) → B(y) in each case
        for (o_first, root_first) in [(true, true), (true, false), (false, true), (false, false)] {
            let mut s = Sig::new();
            let (no, np) = if o_first {
                let o = s.ind("o");
                (o, s.ind("p"))
            } else {
                let p = s.ind("p");
                (s.ind("o"), p)
            };
            let [a, b, dd, ee] = ["A", "B", "D", "E"].map(|n| s.class(n));
            let r = s.role("r");
            let t = s.role("s");
            let ri = s.it.role(RoleName::Inverse(ObjectProperty::new("urn:t:r")));
            let ti = s.it.role(RoleName::Inverse(ObjectProperty::new("urn:t:s")));
            let er = s.some(r, no);
            let et = s.some(t, no);
            let ar = s.all(ri, b);
            let at = s.all(ti, b);
            s.dl.clauses.push((vec![a], vec![dd, ee]));
            s.sub(dd, er);
            s.sub(ee, et);
            s.sub(np, no);
            s.sub(np, ar);
            s.sub(np, at);
            let before: &[Ex] = if root_first { &[ROOT] } else { &[] };
            let d = saturate_after(s, before, Some(a), |_, _| Vec::new());
            assert!(
                d.subs(b),
                "A ⊑ B, o first {o_first}, root first {root_first}"
            );
        }
    }

    /// A sink that keeps what the rules send.
    pub(in crate::classify) struct Probe<'a> {
        pub(in crate::classify) run: &'a DlRun,
        pub(in crate::classify) sent: Vec<(Ex, Concl)>,
        pub(in crate::classify) mine: Vec<Concl>,
    }

    impl Sink for Probe<'_> {
        fn send(&mut self, to: Ex, c: Concl) {
            self.sent.push((to, c));
        }
        fn me(&mut self, c: Concl) {
            self.mine.push(c);
        }
        fn dl(&self) -> &DlRun {
            self.run
        }
    }

    #[test]
    fn a_context_derives_the_consequences_of_its_own_ground_disjunction() {
        // Z's context holds ⊤ → C(a) ∨ C(b) and C ⊑ D: Hyper at the greater constant gives
        // ⊤ → D(a) ∨ C(b) or ⊤ → C(a) ∨ D(b) in Z's context itself, and the root holds no
        // clause with a body, since the run has no markers in the root
        let mut s = Sig::new();
        let na = s.ind("a");
        let nb = s.ind("b");
        let [cc, dd, z] = ["C", "D", "Z"].map(|n| s.class(n));
        s.sub(cc, dd);
        let d = saturate_after(s, &[z], Some(z), |ix, _| {
            vec![(
                vec![],
                vec![XLit::Atom(cc, c(na, ix)), XLit::Atom(cc, c(nb, ix))],
            )]
        });
        let (a, b) = (c(na, &d.ix), c(nb, &d.ix));
        let cs = d.clauses_of(z);
        let has = |h: &[XLit]| {
            cs.iter().any(|(bd, hd)| {
                bd.is_empty() && hd.len() == h.len() && h.iter().all(|l| hd.contains(l))
            })
        };
        let (hi, lo) = if Rooted::a_gt(a, b) { (a, b) } else { (b, a) };
        assert!(has(&[XLit::Atom(dd, hi), XLit::Atom(cc, lo)]), "{cs:?}");
        if super::super::dl_clause::ground_total() {
            assert!(!has(&[XLit::Atom(cc, hi), XLit::Atom(dd, lo)]), "{cs:?}");
        }
        let root = dix(&d.ix).root.unwrap();
        assert!(
            d.clauses_of(root).iter().all(|(bd, _)| bd.is_empty()),
            "{:?}",
            d.clauses_of(root)
        );
    }

    #[test]
    fn a_root_fact_reaches_a_context_that_mentions_the_constant_inside_a_successor_term() {
        // {o} ⊑ G, and Z's context holds ⊤ → K(f_e(o)): Z registers for o and takes the
        // root's G(o)
        let mut s = Sig::new();
        let no = s.ind("o");
        let [g, k, z] = ["G", "K", "Z"].map(|n| s.class(n));
        let r = s.role("r");
        let e = s.some_h(r, k);
        s.sub(no, g);
        let d = saturate_after(s, &[z], Some(z), |ix, _| {
            let RTerm::C(o) = c(no, ix) else { panic!() };
            vec![(vec![], vec![XLit::Atom(k, RTerm::Fc(e, o))])]
        });
        let o = c(no, &d.ix);
        let cs = d.clauses_of(z);
        assert!(
            cs.iter()
                .any(|(bd, hd)| bd.is_empty() && hd == &vec![XLit::Atom(g, o)]),
            "{cs:?}"
        );
    }

    #[test]
    fn a_context_takes_a_successor_over_a_constant_through_its_own_edge() {
        // Z's context holds ⊤ → B(a) ∨ E(x), B ⊑ ∃r.C and C ⊑ ⊥: Z's own Succ over f(a)
        // reaches the hypothetical successor, which refutes C, and Pred along the edge
        // gives ⊤ → E(x), so Z ⊑ E
        let mut s = Sig::new();
        let na = s.ind("a");
        let [b, cc, ee, z] = ["B", "C", "E", "Z"].map(|n| s.class(n));
        let r = s.role("r");
        let e = s.some_h(r, cc);
        s.sub(b, e);
        s.sub(cc, BOTTOM);
        let d = saturate_after(s, &[z], Some(z), |ix, _| {
            vec![(
                vec![],
                vec![XLit::Atom(b, c(na, ix)), XLit::Atom(ee, RTerm::X)],
            )]
        });
        assert!(d.subs(ee), "{:?}", d.clauses_of(z));
        assert!(!d.bottom());
    }

    #[test]
    fn pred_along_an_edge_over_a_constant_replays_in_either_order() {
        // the successor's clauses C(x) → ⊥ and C(x) → s(v, x) reach Z before or after Z
        // has ⊤ → B(a) ∨ E(x) with B ⊑ ∃r.C: Z derives ⊤ → E(x) and ⊤ → s(v, f(a)) ∨ E(x)
        // either way, the role atom between a constant and x returning along an edge over
        // a constant as Table 3 admits for the root
        for clause_first in [true, false] {
            let mut s = Sig::new();
            let na = s.ind("a");
            let nv = s.ind("v");
            let [b, cc, ee, z] = ["B", "C", "E", "Z"].map(|n| s.class(n));
            let r = s.role("r");
            let t = s.role("s");
            let e = s.some_h(r, cc);
            s.sub(b, e);
            let (ix, _) = probe_ix(s);
            let h = dix(&ix).hyp[&e];
            let run = DlRun::new(false, Default::default());
            let mut out = Probe {
                run: &run,
                sent: Vec::new(),
                mine: Vec::new(),
            };
            let (a, v) = (c(na, &ix), c(nv, &ix));
            let inv = inv_of(&ix, dix(&ix));
            let l = |w: XLit| match run.lits.lit(w, inv) {
                Made::Lit(l) => l,
                _ => panic!("a literal"),
            };
            let k1 = run.table.push(Clause::new(vec![Lit::x(cc)], Vec::new()));
            let k2 = run.table.push(Clause::new(
                vec![Lit::x(cc)],
                vec![l(XLit::Role(t, v, RTerm::X))],
            ));
            let mut st = State {
                init: true,
                ..State::default()
            };
            let send = |st: &mut State, out: &mut Probe| {
                assert!(super::super::dl_rules::pred_c(&ix, z, st, h, k1, out));
                assert!(super::super::dl_rules::pred_c(&ix, z, st, h, k2, out));
                assert!(
                    !super::super::dl_rules::pred_c(&ix, z, st, h, k1, out),
                    "a clause is taken once"
                );
            };
            if clause_first {
                send(&mut st, &mut out);
                assert!(out.mine.is_empty());
            }
            ds(&mut st).store.add(Clause::new(
                Vec::new(),
                vec![l(XLit::Atom(b, a)), Lit::x(ee)],
            ));
            super::super::dl_rules::flush(&ix, z, &mut st, &mut out, 100);
            if !clause_first {
                send(&mut st, &mut out);
                super::super::dl_rules::flush(&ix, z, &mut st, &mut out, 100);
            }
            assert!(
                out.mine.contains(&Concl::Sub(ee)),
                "clause first {clause_first}: {:?}",
                out.mine
            );
            assert!(
                out.sent.contains(&(h, Concl::DEdge(z, e))),
                "the edge, clause first {clause_first}"
            );
            let RTerm::C(ua) = a else { panic!() };
            let want = l(XLit::Role(t, v, RTerm::Fc(e, ua)));
            let store = &dl(&st).unwrap().store;
            assert!(
                store
                    .clauses
                    .iter()
                    .any(|c| c.c.body().is_empty() && c.c.head().contains(&want)),
                "s(v, f(a)) ∨ E(x), clause first {clause_first}"
            );
        }
    }

    #[test]
    fn an_assertion_s_successor_meets_its_constant() {
        // r(a, o) as {a} ⊑ ∃r.{o}, {a} ⊑ ∀r.C, A ⊑ {o}: the root's successor for f(a) gives
        // f(a) ≈ o, the root then has r(a, o) and C(o), and A ⊑ C
        for root_first in [true, false] {
            let mut s = Sig::new();
            let na = s.ind("a");
            let no = s.ind("o");
            let [a, cc] = ["A", "C"].map(|n| s.class(n));
            let r = s.role("r");
            let e = s.some_h(r, no);
            let all = s.all(r, cc);
            s.sub(na, e);
            s.sub(na, all);
            s.sub(a, no);
            let before: &[Ex] = if root_first { &[ROOT] } else { &[] };
            let d = saturate_after(s, before, Some(a), |_, _| Vec::new());
            assert!(d.subs(cc), "A ⊑ C, root first {root_first}");
            assert!(!d.bottom());
        }
    }

    #[test]
    fn a_successor_of_the_root_sends_back_what_holds_of_the_constant() {
        // {a} ⊑ ∃r.B, B ⊑ ∃s.{o}, {o} ⊑ ∀s⁻.G, G ⊑ ∀r⁻.K: K(a), and the root's successor
        // took the marker of the ground fact N_a(a), which the root's ⊤ → N_a(a) then
        // subsumes
        let mut s = Sig::new();
        let na = s.ind("a");
        let no = s.ind("o");
        let [b, g, k] = ["B", "G", "K"].map(|n| s.class(n));
        let r = s.role("r");
        let t = s.role("s");
        let ri = s.it.role(RoleName::Inverse(ObjectProperty::new("urn:t:r")));
        let ti = s.it.role(RoleName::Inverse(ObjectProperty::new("urn:t:s")));
        let er = s.some_h(r, b);
        let et = s.some_h(t, no);
        let ag = s.all(ti, g);
        let ak = s.all(ri, k);
        s.sub(na, er);
        s.sub(b, et);
        s.sub(no, ag);
        s.sub(g, ak);
        let h = s.dl.hyp[&er];
        let d = saturate_root(s);
        let ua = c(na, &d.ix);
        assert!(d.has(&[XLit::Atom(k, ua)]), "K(a)");
        let m = XLit::Atom(na, ua);
        assert!(
            d.clauses_of(h)
                .iter()
                .any(|(bd, hd)| bd.iter().all(|l| *l == m) && hd == &vec![m]),
            "the marker of N_a(a)"
        );
        assert!(!d.bottom());
    }

    #[test]
    fn an_unsatisfiable_successor_of_the_root_makes_it_unsatisfiable() {
        // {a} ⊑ ∃r.D, D ⊑ E ⊔ F, E and F unsatisfiable
        let mut s = Sig::new();
        let na = s.ind("a");
        let [dd, ee, ff] = ["D", "E", "F"].map(|n| s.class(n));
        let r = s.role("r");
        let e = s.some_h(r, dd);
        s.sub(na, e);
        s.dl.clauses.push((vec![dd], vec![ee, ff]));
        s.sub(ee, BOTTOM);
        s.sub(ff, BOTTOM);
        let d = saturate_root(s);
        assert!(d.bottom());
    }

    #[test]
    fn a_live_root_clause_omits_a_duplicate_or_weaker_promotion_before_admission() {
        let mut sig = Sig::new();
        let [a, b, c] = ["A", "B", "C"].map(|name| sig.class(name));
        let u = sig.ind("u");
        let (ix, _) = probe_ix(sig);
        let run = DlRun::new(false, Default::default());
        let [a, b, c] = [a, b, c].map(|a| glit(&run, &ix, a, u));
        let ids = [
            vec![a, b],
            vec![a, b],
            vec![a, b, c],
            vec![a, c],
            vec![a],
            vec![a, b],
        ]
        .map(|head| run.table.push(Clause::new(Vec::new(), head)));
        let mut st = State::default();
        let mut out = Stops::new(&run);
        for (id, emitted) in ids.into_iter().zip([true, false, false, true, true, false]) {
            let work = run.work();
            let asked = out.asked;
            let count = dl(&st).map_or(0, |d| d.store.clauses.len());
            assert!(rfact(&ix, &mut st, id, &mut out));
            assert_eq!(run.work() - work, usize::from(emitted));
            assert_eq!(out.asked > asked, emitted);
            assert_eq!(
                dl(&st).unwrap().store.clauses.len() - count,
                usize::from(emitted)
            );
        }
        assert_eq!(out.held, 0);
        assert!(!st.interrupted);
    }

    #[test]
    fn a_conditional_or_retired_root_clause_does_not_omit_a_promotion() {
        let mut sig = Sig::new();
        let [a, b, gate] = ["A", "B", "Gate"].map(|name| sig.class(name));
        let u = sig.ind("u");
        let (ix, _) = probe_ix(sig);
        let run = DlRun::new(false, Default::default());
        let [a, b, gate] = [a, b, gate].map(|a| glit(&run, &ix, a, u));
        let cid = run.table.push(Clause::new(Vec::new(), vec![a, b]));
        for retired in [false, true] {
            let mut st = State::default();
            let body = if retired { Vec::new() } else { vec![gate] };
            let store = &mut ds(&mut st).store;
            assert!(store.add(Clause::new(body, vec![a])).is_some());
            store.clauses[0].set_dead_for_test(retired);
            let mut out = Stops::new(&run);
            let work = run.work();
            assert!(rfact(&ix, &mut st, cid, &mut out));
            assert_eq!(run.work() - work, 1);
            assert_eq!(dl(&st).unwrap().store.clauses.len(), 2);
            assert!(!st.interrupted);
        }
    }

    #[test]
    fn wide_promotions_poll_the_signature_and_the_admitted_head_copy() {
        let mut sig = Sig::new();
        let classes: Vec<_> = (0..=METER_CHECK)
            .map(|i| sig.class(&format!("C{i}")))
            .collect();
        let u = sig.ind("u");
        let (ix, _) = probe_ix(sig);
        let run = DlRun::new(false, Default::default());
        let head = classes.into_iter().map(|a| glit(&run, &ix, a, u)).collect();
        let cid = run.table.push(Clause::new(Vec::new(), head));
        for existing_store in [false, true] {
            let mut st = State::default();
            if existing_store {
                ds(&mut st);
            }
            let mut out = Stops::new(&run);
            out.grant = true;
            out.refuse = true;
            assert!(rfact(&ix, &mut st, cid, &mut out));
            assert_eq!(out.polls.get(), 1);
            assert_eq!(out.asked == 0, existing_store);
            assert_eq!(out.held, 0);
            assert_eq!(run.work(), 0);
            assert!(st.interrupted);
        }

        let mut st = State::default();
        let mut out = Stops::new(&run);
        out.budget = Some(0);
        assert!(rfact(&ix, &mut st, cid, &mut out));
        assert!(out.asked > 0);
        assert_eq!(out.held, 0);
        assert_eq!(run.work(), 0);
        assert!(st.interrupted);
    }

    #[test]
    fn a_hypothetical_successor_s_unconditional_ground_fact_goes_to_the_root() {
        // the hypothetical successor of ∃r.D holds ⊤ → t(x, b) ∨ E(x) and ⊤ → t(x, b) under
        // ⊤ ⊑ ∀t.G: the clause with E(x) gives ⊤ → G(b) ∨ E(x), which the context keeps,
        // and the other gives the fact ⊤ → G(b), which goes to the root and is not kept
        let mut s = Sig::new();
        let nb = s.ind("b");
        let [dd, ee, g] = ["D", "E", "G"].map(|n| s.class(n));
        let r = s.role("r");
        let t = s.role("t");
        let er = s.some_h(r, dd);
        let ag = s.all(t, g);
        s.sub(TOP, ag);
        let (ix, root) = probe_ix(s);
        let h = dix(&ix).hyp[&er];
        let run = DlRun::new(false, Default::default());
        let mut out = Probe {
            run: &run,
            sent: Vec::new(),
            mine: Vec::new(),
        };
        let ub = c(nb, &ix);
        let inv = inv_of(&ix, dix(&ix));
        let l = |w: XLit| match run.lits.lit(w, inv) {
            Made::Lit(l) => l,
            _ => panic!("a literal"),
        };
        let mut st = State {
            init: true,
            ..State::default()
        };
        st.subs.insert(TOP);
        st.subs.insert(ag);
        let tb = l(XLit::Role(t, RTerm::X, ub));
        let gb = l(XLit::Atom(g, ub));
        let kept = |st: &State, head: &[Lit]| {
            dl(st).unwrap().store.live_clauses().any(|c| {
                c.c.body().is_empty() && {
                    let mut h = c.c.head().to_vec();
                    h.sort_unstable();
                    let mut w = head.to_vec();
                    w.sort_unstable();
                    h == w
                }
            })
        };
        ds(&mut st)
            .store
            .add(Clause::new(Vec::new(), vec![tb, Lit::x(ee)]));
        super::super::dl_rules::flush(&ix, h, &mut st, &mut out, 100);
        assert!(kept(&st, &[gb, Lit::x(ee)]), "⊤ → G(b) ∨ E(x) is kept");
        assert!(
            !out.sent.iter().any(|(_, c)| matches!(c, Concl::RFact(_))),
            "a clause over x stays: {:?}",
            out.sent
        );
        ds(&mut st).store.add(Clause::new(Vec::new(), vec![tb]));
        super::super::dl_rules::flush(&ix, h, &mut st, &mut out, 100);
        let facts: Vec<&Clause> = out
            .sent
            .iter()
            .filter_map(|(to, c)| match c {
                Concl::RFact(cid) if *to == root => Some(run.table.get(*cid)),
                _ => None,
            })
            .collect();
        assert_eq!(facts.len(), 1, "one fact to the root: {:?}", out.sent);
        assert!(
            facts[0].body().is_empty() && facts[0].head() == [gb],
            "⊤ → G(b)"
        );
        assert!(!kept(&st, &[gb]), "the fact is not kept");
    }

    #[test]
    fn an_inconsistency_a_hypothetical_successor_finds_without_assumptions_reaches_the_root() {
        // {a} ⊑ ∃r.D, ⊤ ⊑ ∃t.{b}, ⊤ ⊑ ∀t.E, E ⊑ ⊥: every element has b as a t-successor, so
        // b is in E and the ontology is inconsistent, which the root's successor for f(a)
        // finds as the empty clause with an empty body
        let mut s = Sig::new();
        let na = s.ind("a");
        let nb = s.ind("b");
        let [dd, ee] = ["D", "E"].map(|n| s.class(n));
        let r = s.role("r");
        let t = s.role("t");
        let er = s.some_h(r, dd);
        let et = s.some_h(t, nb);
        let ae = s.all(t, ee);
        s.sub(na, er);
        s.sub(TOP, et);
        s.sub(TOP, ae);
        s.sub(ee, BOTTOM);
        let d = saturate_root(s);
        assert!(d.bottom());
    }

    #[test]
    fn a_selected_clause_headed_by_an_atom_over_x_still_takes_the_hyper_over_x() {
        // Q ⊑ ∃s.D, Q ⊑ ∃t.{a}, Q ⊑ ∀t.∀r.A, D ⊑ ∃r⁻.{a}, A ⊑ ⊥: a Q has ∀r.A at a and a D
        // reached from a by r, which is in A, so Q is unsatisfiable. The D context holds
        // the marker of ∀r.A(a) and the local role atom r(a, x), whose Hyper gives the
        // selected clause ∀r.A(a) → A(x), which Pred cannot carry, so the context itself
        // takes the Hyper over x to ∀r.A(a) → ⊥
        let mut s = Sig::new();
        let na = s.ind("a");
        let [q, dd, aa] = ["Q", "D", "A"].map(|n| s.class(n));
        let r = s.role("r");
        let t = s.role("t");
        let sr = s.role("s");
        let ri = s.it.role(RoleName::Inverse(ObjectProperty::new("urn:t:r")));
        let es = s.some_h(sr, dd);
        let et = s.some_h(t, na);
        let ara = s.all(r, aa);
        let atra = s.all(t, ara);
        let eri = s.some_h(ri, na);
        s.sub(q, es);
        s.sub(q, et);
        s.sub(q, atra);
        s.sub(dd, eri);
        s.sub(aa, BOTTOM);
        let d = saturate_at(s, Some(q));
        assert!(d.bottom(), "Q ⊑ ⊥");
    }

    /// The index and a probe over a signature whose root is made here.
    pub(in crate::classify) fn probe_ix(mut s: Sig) -> (Index, Ex) {
        let root = s.it.fresh_class();
        s.dl.root = Some(root);
        s.ax.dl = Some(Box::new(std::mem::take(&mut s.dl)));
        (
            Index::build(&s.ax, &mut s.it, None, &|| false).unwrap(),
            root,
        )
    }

    #[test]
    fn a_marker_is_no_premise_of_join() {
        // A(o) → A(o) and A(o) → B(o) in a context other than the root, in both orders:
        // Join derives nothing
        for marker_first in [true, false] {
            let mut s = Sig::new();
            let no = s.ind("o");
            let [a, b] = ["A", "B"].map(|n| s.class(n));
            let (ix, _) = probe_ix(s);
            let run = DlRun::new(false, Default::default());
            let mut out = Probe {
                run: &run,
                sent: Vec::new(),
                mine: Vec::new(),
            };
            let o = c(no, &ix);
            let inv = inv_of(&ix, dix(&ix));
            let l = |v: XLit| match run.lits.lit(v, inv) {
                Made::Lit(l) => l,
                _ => panic!("a literal"),
            };
            let (ao, bo) = (l(XLit::Atom(a, o)), l(XLit::Atom(b, o)));
            let mut st = State {
                init: true,
                ..State::default()
            };
            let mut cs = vec![
                Clause::new(vec![ao], vec![ao]),
                Clause::new(vec![ao], vec![bo]),
            ];
            if !marker_first {
                cs.reverse();
            }
            for c in cs {
                ds(&mut st).store.add(c);
            }
            super::super::dl_rules::flush(&ix, a, &mut st, &mut out, 100);
            assert_eq!(run.work(), 0, "marker first {marker_first}");
        }
    }

    #[test]
    fn the_root_s_state_is_counted_when_made() {
        let s = Sig::new();
        let (ix, _) = probe_ix(s);
        let run = DlRun::new(false, Default::default());
        let mut out = Probe {
            run: &run,
            sent: Vec::new(),
            mine: Vec::new(),
        };
        let mut st = State::default();
        init(&ix, &mut st, &mut out);
        assert!(dl(&st).unwrap().root.is_some());
        assert!(run.bytes() >= std::mem::size_of::<RootSt>());
    }

    #[test]
    fn every_predecessor_of_a_rooted_run_takes_a_clause_over_any_role_of_its_successor() {
        // a successor by r, with r not below s, holds s(y, x) → K(y): the root and another
        // predecessor by r get it whether they register before or after the clause, since
        // a predecessor may reach the successor over f_e(u) and finds the role premises
        // itself, and Pred over f_e(x) refuses the clause at the predecessor
        for register_first in [true, false] {
            let mut s = Sig::new();
            let _ = s.ind("a");
            let [a, b, k] = ["A", "B", "K"].map(|n| s.class(n));
            let r = s.role("r");
            let t = s.role("s");
            let e = s.some(r, b);
            let (ix, root) = probe_ix(s);
            let run = DlRun::new(false, Default::default());
            let mut out = Probe {
                run: &run,
                sent: Vec::new(),
                mine: Vec::new(),
            };
            let mut st = State {
                init: true,
                ..State::default()
            };
            let add = |st: &mut State, out: &mut Probe| {
                ds(st)
                    .store
                    .add(Clause::new(vec![Lit::ry(t)], vec![Lit::y(k)]));
                super::super::dl_rules::flush(&ix, b, st, out, 100);
            };
            if !register_first {
                add(&mut st, &mut out);
            }
            super::super::dl_rules::dedge(&ix, b, &mut st, root, e, &mut out);
            super::super::dl_rules::dedge(&ix, b, &mut st, a, e, &mut out);
            if register_first {
                add(&mut st, &mut out);
            }
            let to = |v: Ex| {
                out.sent
                    .iter()
                    .any(|&(w, c)| w == v && matches!(c, Concl::PredC(f, _) if f == b))
            };
            assert!(to(root), "the root, register first {register_first}");
            assert!(
                to(a),
                "another predecessor, register first {register_first}"
            );
        }
    }

    #[test]
    fn the_root_counts_the_clauses_its_successors_send() {
        let mut s = Sig::new();
        let _ = s.ind("a");
        let b = s.class("B");
        let (ix, _) = probe_ix(s);
        let run = DlRun::new(false, Default::default());
        let mut out = Probe {
            run: &run,
            sent: Vec::new(),
            mine: Vec::new(),
        };
        let cid = run.table.push(Clause::new(Vec::new(), vec![Lit::y(b)]));
        let mut st = State {
            init: true,
            ..State::default()
        };
        ds(&mut st);
        let before = run.bytes();
        let root = dix(&ix).root.unwrap();
        assert!(super::super::dl_rules::pred_c(
            &ix, root, &mut st, b, cid, &mut out
        ));
        assert!(
            !super::super::dl_rules::pred_c(&ix, root, &mut st, b, cid, &mut out),
            "a clause is taken once"
        );
        assert!(run.bytes() > before);
    }

    #[test]
    fn every_predecessor_of_a_rooted_run_takes_a_propagation_over_any_role_of_its_successor() {
        // B's context by r, with r not below s, holds ∀s⁻.K as a unit: the root and another
        // predecessor by r get s(y, x) → K(y) whether they register before or after the
        // unit, as above
        for register_first in [true, false] {
            let mut s = Sig::new();
            let _ = s.ind("a");
            let [a, b, k] = ["A", "B", "K"].map(|n| s.class(n));
            let r = s.role("r");
            let _ = s.role("s");
            let si = s.it.role(RoleName::Inverse(ObjectProperty::new("urn:t:s")));
            let e = s.some(r, b);
            let all = s.all(si, k);
            let (ix, root) = probe_ix(s);
            let run = DlRun::new(false, Default::default());
            let mut out = Probe {
                run: &run,
                sent: Vec::new(),
                mine: Vec::new(),
            };
            let mut st = State {
                init: true,
                ..State::default()
            };
            ds(&mut st);
            if !register_first {
                super::super::dl_rules::sub(&ix, b, &mut st, all, &mut out);
            }
            super::super::dl_rules::dedge(&ix, b, &mut st, root, e, &mut out);
            super::super::dl_rules::dedge(&ix, b, &mut st, a, e, &mut out);
            if register_first {
                super::super::dl_rules::sub(&ix, b, &mut st, all, &mut out);
            }
            let to = |v: Ex| {
                out.sent
                    .iter()
                    .any(|&(w, c)| w == v && matches!(c, Concl::PredC(f, _) if f == b))
            };
            assert!(to(root), "the root, register first {register_first}");
            assert!(
                to(a),
                "another predecessor, register first {register_first}"
            );
        }
    }

    /// A probe run of the context `me` over the clauses `seed`, flushed, with the live
    /// clauses of its store in general form.
    fn probe_flush(
        s: Sig,
        me: impl Fn(Ex) -> Ex,
        seed: impl Fn(&Index, &dyn Fn(XLit) -> Lit) -> Vec<(Vec<XLit>, Vec<XLit>)>,
    ) -> Vec<(Vec<XLit>, Vec<XLit>)> {
        let (ix, root) = probe_ix(s);
        let run = DlRun::new(false, Default::default());
        let mut out = Probe {
            run: &run,
            sent: Vec::new(),
            mine: Vec::new(),
        };
        let inv = inv_of(&ix, dix(&ix));
        let l = |v: XLit| match run.lits.lit(v, inv) {
            Made::Lit(l) => l,
            _ => panic!("a literal"),
        };
        let mut st = State {
            init: true,
            ..State::default()
        };
        for (b, h) in seed(&ix, &l) {
            ds(&mut st).store.add(Clause::new(
                b.iter().copied().map(l).collect(),
                h.iter().copied().map(l).collect(),
            ));
        }
        let me = me(root);
        if me == root {
            flush(&ix, &mut st, &mut out, 100);
        } else {
            super::super::dl_rules::flush(&ix, me, &mut st, &mut out, 100);
        }
        let v = |ls: &[Lit]| ls.iter().map(|&l| run.lits.view(l, inv)).collect();
        dl(&st)
            .unwrap()
            .store
            .live_clauses()
            .map(|c| (v(c.c.body()), v(c.c.head())))
            .collect()
    }

    /// A root store for the tests of item 1260: Z registered with the root for the constant
    /// a, then `first` and `then` in that order, and 32 facts `⊤ → B_i(a)`. Clauses of one
    /// literal are processed in that order, before those of more, and the root offers each
    /// fact it processes to Z. The answer holds the index and the root's state.
    fn stop_store(
        s: Sig,
        z: Ex,
        na: Ex,
        first: (Vec<Ex>, Vec<Ex>),
        then: (Vec<Ex>, Vec<Ex>),
        run: &DlRun,
    ) -> (Index, State) {
        let mut s = s;
        let bs: Vec<Ex> = (0..32).map(|i| s.class(&format!("B{i}"))).collect();
        let (ix, _) = probe_ix(s);
        let inv = inv_of(&ix, dix(&ix));
        let u = c(na, &ix);
        let RTerm::C(cu) = u else {
            panic!("a constant")
        };
        let l = |a: Ex| match run.lits.lit(XLit::Atom(a, u), inv) {
            Made::Lit(l) => l,
            _ => panic!("a literal"),
        };
        let mut st = State {
            init: true,
            ..State::default()
        };
        let mut prep = Probe {
            run,
            sent: Vec::new(),
            mine: Vec::new(),
        };
        assert!(redge(&mut st, z, cu, &mut prep));
        assert!(prep.sent.is_empty());
        let x = ds(&mut st);
        for (b, h) in [first, then]
            .into_iter()
            .chain(bs.iter().map(|&b| (vec![], vec![b])))
        {
            x.store.add(Clause::new(
                b.into_iter().map(l).collect(),
                h.into_iter().map(l).collect(),
            ));
        }
        (ix, st)
    }

    /// The root's flush ends at the empty clause the root derives, which waits on the
    /// root's own list, before it offers the clause whose Join derived it or processes the
    /// next one, where it went on to offer that clause and to process and offer the 32
    /// facts after it (roadmap item 1260).
    #[test]
    fn the_root_s_flush_ends_at_a_pending_empty_clause() {
        let mut s = Sig::new();
        let na = s.ind("a");
        let [a, z] = ["A", "Z"].map(|n| s.class(n));
        let run = DlRun::new(false, Default::default());
        // A(a) → ⊥, then ⊤ → A(a), whose Join with it is the empty clause
        let (ix, mut st) = stop_store(s, z, na, (vec![a], vec![]), (vec![], vec![a]), &run);
        let mut out = Probe {
            run: &run,
            sent: Vec::new(),
            mine: Vec::new(),
        };
        let n = flush(&ix, &mut st, &mut out, 100);
        assert!(out.mine.contains(&Concl::Sub(BOTTOM)), "{:?}", out.mine);
        let offered = out
            .sent
            .iter()
            .filter(|(w, c)| *w == z && matches!(c, Concl::RPred(_)))
            .count();
        assert_eq!(
            (n, offered),
            (2, 0),
            "clauses processed and offered at the empty clause"
        );
    }

    /// The root's flush clears the mark of an empty clause that an earlier derivation left
    /// on the root's list, which the activation applies before the flush, so that the mark
    /// ends no later flush and stops no later derivation (roadmap item 1260).
    #[test]
    fn the_root_s_flush_starts_without_a_spent_empty_clause() {
        let mut s = Sig::new();
        let na = s.ind("a");
        let [a, cc, z] = ["A", "C", "Z"].map(|n| s.class(n));
        let run = DlRun::new(false, Default::default());
        let (ix, mut st) = stop_store(s, z, na, (vec![a], vec![cc]), (vec![], vec![a]), &run);
        run.root_empty
            .store(true, std::sync::atomic::Ordering::Relaxed);
        let mut out = Probe {
            run: &run,
            sent: Vec::new(),
            mine: Vec::new(),
        };
        let n = flush(&ix, &mut st, &mut out, 100);
        assert!(n >= 34, "{n} clauses processed");
        assert!(!run.root_empty.load(std::sync::atomic::Ordering::Relaxed));
        assert!(out.mine.is_empty(), "{:?}", out.mine);
    }

    /// A sink that stops the run at the first conclusion the rules derive, and whose
    /// admissions do not check the stop, so that what the root's flush does after a stop
    /// shows in what it sends. A stepped one answers its checks false and gives way from
    /// there, as an activation of a run in steps does that passed the bound by its own
    /// count, without a stop of the run.
    struct StopAtWork<'a> {
        run: &'a DlRun,
        sent: Vec<(Ex, Concl)>,
        stopped: bool,
        at_stop: Option<usize>,
        stepped: bool,
    }

    impl Sink for StopAtWork<'_> {
        fn send(&mut self, to: Ex, c: Concl) {
            self.sent.push((to, c));
        }
        fn me(&mut self, _: Concl) {}
        fn dl(&self) -> &DlRun {
            self.run
        }
        fn admit_dl(&mut self, _: usize) -> bool {
            true
        }
        fn worked(&mut self, n: usize) {
            self.run.count(n);
            if !self.stopped {
                self.stopped = true;
                self.at_stop = Some(self.sent.len());
            }
        }
        fn go_on(&self) -> bool {
            !self.stopped
        }
        fn stopped(&self) -> bool {
            self.stopped && !self.stepped
        }
        fn pause(&self) -> bool {
            self.stopped && self.stepped
        }
    }

    /// A stop of the run while the root's rules process a clause ends the root's flush
    /// before it offers the clause, where it went on to list the clause for the contexts
    /// that register later and to offer it to the registered ones (roadmap item 1260). The
    /// saturation's admissions refuse once the run stopped, and the sink's do not, so that
    /// the listing shows what the flush itself does after the stop.
    #[test]
    fn the_root_s_flush_offers_nothing_after_a_stop() {
        let mut s = Sig::new();
        let na = s.ind("a");
        let [a, cc, dd, e, z] = ["A", "C", "D", "E", "Z"].map(|n| s.class(n));
        s.dl.clauses.push((vec![a], vec![cc, dd]));
        let run = DlRun::new(false, Default::default());
        // ⊤ → A(a) first, whose Hyper with A ⊑ C ⊔ D derives ⊤ → C(a) ∨ D(a) and stops the
        // run, then ⊤ → E(a)
        let (ix, mut st) = stop_store(s, z, na, (vec![], vec![a]), (vec![], vec![e]), &run);
        let mut out = StopAtWork {
            run: &run,
            sent: Vec::new(),
            stopped: false,
            at_stop: None,
            stepped: false,
        };
        let n = flush(&ix, &mut st, &mut out, 100);
        let at = out.at_stop.expect("Hyper stops the run");
        assert_eq!(n, 1, "the first clause stops the run");
        assert_eq!(
            out.sent.len(),
            at,
            "sent after the stop: {:?}",
            &out.sent[at..]
        );
        let r = dl(&st)
            .and_then(|x| x.root.as_deref())
            .expect("the root's state");
        assert!(
            r.ready.values().all(|v| v.is_empty()),
            "listed after the stop: {:?}",
            r.ready
        );
        assert!(st.interrupted);
    }

    /// An activation of a run in steps whose own count passed the bound, which answers
    /// the checks of the bounds false without a stop of the run, ends the root's flush
    /// after the clause it offered, as it ends the flush of another context, where the
    /// root's flush went on to the 33 clauses after it (roadmap item 1260).
    #[test]
    fn the_root_s_flush_gives_way_past_a_stepped_bound() {
        let mut s = Sig::new();
        let na = s.ind("a");
        let [a, cc, dd, e, z] = ["A", "C", "D", "E", "Z"].map(|n| s.class(n));
        s.dl.clauses.push((vec![a], vec![cc, dd]));
        let run = DlRun::new(false, Default::default());
        let (ix, mut st) = stop_store(s, z, na, (vec![], vec![a]), (vec![], vec![e]), &run);
        let mut out = StopAtWork {
            run: &run,
            sent: Vec::new(),
            stopped: false,
            at_stop: None,
            stepped: true,
        };
        let n = flush(&ix, &mut st, &mut out, 100);
        assert!(out.at_stop.is_some(), "Hyper passes the bound");
        assert_eq!(n, 1, "clauses processed past the bound");
        // the clause it processed is offered, since a give-way keeps the rest queued
        let r = dl(&st)
            .and_then(|x| x.root.as_deref())
            .expect("the root's state");
        assert!(r.ready.values().any(|v| !v.is_empty()), "{:?}", r.ready);
    }

    /// The pair count of the marker pass charges its reads and checks the bounds after
    /// every [`METER_CHECK`] of them and at its end, and a refusal at any check ends it
    /// with no answer and no further check (roadmap item 1260).
    #[test]
    fn the_marker_count_ends_at_a_refused_check() {
        // one holder of 64 ground literals over a constant that 32 contexts the root
        // reaches registered for, none of them a successor of the holder
        const L: usize = 64;
        const D: usize = 32;
        let mut sig = Sig::new();
        let k = sig.class("K");
        let ss: Vec<Ex> = (0..L).map(|i| sig.class(&format!("S{i}"))).collect();
        let dests: Vec<Ex> = (0..D).map(|i| sig.class(&format!("D{i}"))).collect();
        let u = sig.ind("u");
        let (ix, root) = probe_ix(sig);
        let run = DlRun::new(false, Default::default());
        let RTerm::C(cu) = c(u, &ix) else { panic!() };
        let ctx = |me: Ex| MarkerCtx {
            me,
            held: vec![],
            succ: vec![],
            edges: vec![],
            units: vec![],
        };
        let mut cs = vec![MarkerCtx {
            succ: dests.iter().copied().chain([k]).collect(),
            edges: vec![(cu, dests.clone())],
            ..ctx(root)
        }];
        cs.extend(dests.iter().map(|&d| ctx(d)));
        cs.push(MarkerCtx {
            held: ss.iter().map(|&s| glit(&run, &ix, s, u)).collect(),
            ..ctx(k)
        });
        let mut polls = 0;
        let (trips, _) = marker_trips(&ix, &cs, &run.lits, None, &mut |_| {
            polls += 1;
            true
        })
        .expect("a count that goes on");
        let pairs = L * D;
        assert_eq!(trips[0][2], pairs);
        assert_eq!(trips[0][0], L);
        assert!(polls > pairs / METER_CHECK, "{polls} checks");
        for refuse in 0..polls {
            let mut calls = 0;
            let got = marker_trips(&ix, &cs, &run.lits, None, &mut |_| {
                calls += 1;
                calls <= refuse
            });
            assert!(got.is_none(), "a refusal at check {refuse} of {polls}");
            assert_eq!(calls, refuse + 1, "checks after a refusal at {refuse}");
        }
    }

    /// The pair count of the marker pass reads one list of 10,000 successors of a holder
    /// and one list of 4,096 registrations of the root entry by entry, so that no more
    /// than [`METER_CHECK`] entries are visited between two checks of the bounds, and a
    /// refusal of a check inside a list ends the count there (roadmap item 1260).
    #[test]
    fn the_marker_count_checks_between_the_entries_of_one_list() {
        use super::super::dl_rules::meter_probe;
        const W: Ex = 10_000;
        const D: usize = 4096;
        let mut sig = Sig::new();
        let k = sig.class("K");
        let a = sig.class("S");
        let dests: Vec<Ex> = (0..D).map(|i| sig.class(&format!("D{i}"))).collect();
        let u = sig.ind("u");
        let (ix, root) = probe_ix(sig);
        let run = DlRun::new(false, Default::default());
        let RTerm::C(cu) = c(u, &ix) else { panic!() };
        let ctx = |me: Ex| MarkerCtx {
            me,
            held: vec![],
            succ: vec![],
            edges: vec![],
            units: vec![],
        };
        let mut cs = vec![MarkerCtx {
            succ: dests.clone(),
            edges: vec![(cu, dests.clone())],
            ..ctx(root)
        }];
        cs.extend(dests.iter().map(|&d| ctx(d)));
        cs.push(MarkerCtx {
            held: vec![glit(&run, &ix, a, u)],
            succ: (500_000..500_000 + W).collect(),
            ..ctx(k)
        });
        let _ = meter_probe::take_gap();
        let mut polls = 0;
        let got = marker_trips(&ix, &cs, &run.lits, None, &mut |_| {
            polls += 1;
            true
        });
        let made = meter_probe::take_gap();
        let (trips, _) = got.expect("a count that goes on");
        assert_eq!(trips[0][2], D);
        assert!(
            made <= METER_CHECK,
            "{made} entries visited between two checks"
        );
        assert!(polls > 2 * W as usize / METER_CHECK, "{polls} checks");
        for refuse in [polls / 3, polls / 2, polls - 1] {
            let _ = meter_probe::take_gap();
            let mut calls = 0;
            let got = marker_trips(&ix, &cs, &run.lits, None, &mut |_| {
                calls += 1;
                calls <= refuse
            });
            let made = meter_probe::take_gap();
            assert!(got.is_none(), "a refusal at check {refuse} of {polls}");
            assert_eq!(calls, refuse + 1, "checks after a refusal at {refuse}");
            assert!(
                made <= METER_CHECK,
                "{made} entries visited, refusal at {refuse}"
            );
        }
    }

    /// The copy of the marker pass reads the root's one list of 10,000 registrations and its
    /// 5,000 subsumers entry by entry, so that no more than [`METER_CHECK`] entries are
    /// visited between two checks of the bounds (roadmap item 1260).
    #[test]
    fn the_marker_copy_checks_between_the_entries_of_one_list() {
        use super::super::dl_rules::meter_probe;
        let mut sig = Sig::new();
        let u = sig.ind("u");
        let subs: Vec<Ex> = (0..5000).map(|i| sig.class(&format!("A{i}"))).collect();
        let (ix, root) = probe_ix(sig);
        let run = DlRun::new(false, Default::default());
        let RTerm::C(cu) = c(u, &ix) else { panic!() };
        let mut st = State {
            init: true,
            ..State::default()
        };
        let mut out = Probe {
            run: &run,
            sent: Vec::new(),
            mine: Vec::new(),
        };
        for v in 0..10_000 {
            assert!(redge(&mut st, 500_000 + v, cu, &mut out));
        }
        for &a in &subs {
            st.subs.insert(a);
        }
        let _ = meter_probe::take_gap();
        let m = marker_ctx(&ix, root, &st, &run.lits, &mut |_| true, &mut |_| true)
            .expect("a copy that goes on")
            .expect("the root's copy");
        let made = meter_probe::take_gap();
        assert_eq!(m.edges.iter().map(|(_, v)| v.len()).sum::<usize>(), 10_000);
        assert!(
            made <= METER_CHECK,
            "{made} entries visited between two checks"
        );
    }

    /// The copy of the marker pass reads the root's registrations for 2,000 constants one
    /// constant at a time as it sizes what it admits, so that no more than [`METER_CHECK`]
    /// entries are visited between two checks of the bounds (roadmap item 1260).
    #[test]
    fn the_marker_copy_checks_while_it_sizes_the_registrations() {
        use super::super::dl_rules::meter_probe;
        let mut sig = Sig::new();
        let us: Vec<Ex> = (0..2000).map(|i| sig.ind(&format!("u{i}"))).collect();
        let (ix, root) = probe_ix(sig);
        let run = DlRun::new(false, Default::default());
        let mut st = State {
            init: true,
            ..State::default()
        };
        let mut out = Probe {
            run: &run,
            sent: Vec::new(),
            mine: Vec::new(),
        };
        for (i, &u) in us.iter().enumerate() {
            let RTerm::C(cu) = c(u, &ix) else { panic!() };
            assert!(redge(&mut st, 500_000 + i as Ex, cu, &mut out));
        }
        let _ = meter_probe::take_gap();
        let m = marker_ctx(&ix, root, &st, &run.lits, &mut |_| true, &mut |_| true)
            .expect("a copy that goes on")
            .expect("the root's copy");
        let made = meter_probe::take_gap();
        assert_eq!(m.edges.len(), 2000);
        assert!(
            made <= METER_CHECK,
            "{made} entries visited between two checks"
        );
    }

    /// The copy of the marker pass removes the repeats of 2,000 successors of a context one
    /// successor at a time, so that no more than [`METER_CHECK`] entries are visited between
    /// two checks of the bounds (roadmap item 1260).
    #[test]
    fn the_marker_copy_checks_while_it_removes_repeated_successors() {
        use super::super::dl_rules::meter_probe;
        let mut sig = Sig::new();
        let r = sig.role("r");
        let fs: Vec<Ex> = (0..2000).map(|i| sig.class(&format!("F{i}"))).collect();
        let es: Vec<Ex> = fs.iter().map(|&f| sig.some(r, f)).collect();
        let k = sig.class("K");
        let (ix, _) = probe_ix(sig);
        let mut st = State {
            init: true,
            ..State::default()
        };
        ds(&mut st);
        for &e in &es {
            st.subs.insert(e);
        }
        let run = DlRun::new(false, Default::default());
        let _ = meter_probe::take_gap();
        let m = marker_ctx(&ix, k, &st, &run.lits, &mut |_| true, &mut |_| true)
            .expect("a copy that goes on")
            .expect("a copy");
        let made = meter_probe::take_gap();
        assert!(!m.succ.is_empty());
        assert!(
            made <= METER_CHECK,
            "{made} entries visited between two checks"
        );
    }

    /// The counts that the marker pass adds up as it makes each copy size its search as a
    /// scan of the copies does (roadmap item 1260).
    #[test]
    fn the_marker_search_is_sized_from_the_counts_of_its_copies() {
        let ctx = |me: Ex, s: usize, u: usize, e: usize| MarkerCtx {
            me,
            held: vec![],
            succ: (0..s as Ex).collect(),
            edges: (0..e as u32).map(|i| (i, vec![])).collect(),
            units: vec![Lit::xl(0); u],
        };
        let cs = vec![ctx(1, 3, 2, 5), ctx(2, 0, 0, 0), ctx(3, 7, 1, 0)];
        let mut size = MarkerSize::default();
        for c in &cs {
            size.add(c);
        }
        let scanned = MarkerSize {
            n: cs.len(),
            succ: cs.iter().map(|c| c.succ.len()).sum(),
            root: cs.iter().map(|c| c.units.len() + c.edges.len()).sum(),
        };
        assert_eq!(
            (size.n, size.succ, size.root),
            (scanned.n, scanned.succ, scanned.root)
        );
        assert_eq!((size.n, size.succ, size.root), (3, 10, 8));
        assert_eq!(marker_search_bytes(size), marker_search_bytes(scanned));
        assert!(marker_search_bytes(size) > marker_search_bytes(MarkerSize::default()));
    }

    /// A sink that counts the admissions asked of it after the root derived the empty
    /// clause, which waits on the root's own list.
    struct AfterBottom<'a> {
        run: &'a DlRun,
        bottom: bool,
        after: usize,
    }

    impl Sink for AfterBottom<'_> {
        fn send(&mut self, _: Ex, _: Concl) {}
        fn me(&mut self, c: Concl) {
            if c == Concl::Sub(BOTTOM) {
                self.bottom = true;
            }
        }
        fn dl(&self) -> &DlRun {
            self.run
        }
        fn reserve_data(&mut self, _: usize) -> bool {
            self.after += self.bottom as usize;
            true
        }
        fn admit_data(&mut self, _: usize) -> bool {
            self.after += self.bottom as usize;
            true
        }
        fn admit_dl(&mut self, _: usize) -> bool {
            self.after += self.bottom as usize;
            true
        }
    }

    /// The root's inferences over the constant a: the literal maker and a fact `⊤ → A(a)`.
    fn root_sides(ix: &Index, run: &DlRun, na: Ex) -> impl Fn(Ex) -> Side {
        let inv = inv_of(ix, dix(ix));
        let u = c(na, ix);
        let lits = &run.lits;
        let l = move |a: Ex| match lits.lit(XLit::Atom(a, u), inv) {
            Made::Lit(l) => l,
            _ => panic!("a literal"),
        };
        move |a: Ex| (Vec::new(), vec![l(a)])
    }

    /// The empty clause that the root derives from an inference's first conclusion ends the
    /// delivery of the inference's other conclusions and products, which admit no scratch
    /// after it, and leaves the empty clause waiting on the root's list with the context
    /// not interrupted (roadmap item 1260).
    #[test]
    fn an_empty_clause_ends_the_drain_before_its_products() {
        let mut s = Sig::new();
        let na = s.ind("a");
        let [p, q, r] = ["P", "Q", "R"].map(|n| s.class(n));
        let (ix, _) = probe_ix(s);
        let run = DlRun::new(false, Default::default());
        let side = root_sides(&ix, &run, na);
        let mut found = Found::default();
        found.root = true;
        // ⊤ → ⊥(a), which the root derives as the empty clause
        found.push(side(BOTTOM));
        found.push(side(p));
        let lists = || vec![vec![side(p), side(q)], vec![side(r)]];
        found.ground_products(lists(), (Vec::new(), Vec::new()));
        found.products(lists(), (Vec::new(), Vec::new()));
        let mut st = State {
            init: true,
            ..State::default()
        };
        ds(&mut st);
        let mut out = AfterBottom {
            run: &run,
            bottom: false,
            after: 0,
        };
        super::super::dl_rules::drain_with(&ix, &mut st, found, &mut out, &RootDerive);
        assert!(out.bottom, "the empty clause waits on the root's list");
        assert_eq!(out.after, 0, "admissions after the empty clause");
        assert!(!st.interrupted);
    }

    /// The empty clause that the root derives from the first choice of a ground product ends
    /// the product before its next choice, which admits nothing after it, and leaves the
    /// context not interrupted (roadmap item 1260).
    #[test]
    fn an_empty_clause_ends_a_ground_product_before_its_next_choice() {
        let mut s = Sig::new();
        let na = s.ind("a");
        let [p, q, r] = ["P", "Q", "R"].map(|n| s.class(n));
        let (ix, _) = probe_ix(s);
        let run = DlRun::new(false, Default::default());
        let side = root_sides(&ix, &run, na);
        let mut found = Found::default();
        found.root = true;
        found.ground_products(
            vec![vec![side(BOTTOM), side(p), side(q), side(r)]],
            (Vec::new(), Vec::new()),
        );
        let mut st = State {
            init: true,
            ..State::default()
        };
        ds(&mut st);
        let mut out = AfterBottom {
            run: &run,
            bottom: false,
            after: 0,
        };
        super::super::dl_rules::drain_with(&ix, &mut st, found, &mut out, &RootDerive);
        assert!(out.bottom, "the empty clause waits on the root's list");
        assert_eq!(out.after, 0, "admissions after the empty clause");
        assert!(!st.interrupted);
    }

    /// The root's flush that derives the empty clause from a Join on its clause admits
    /// nothing after it, as it ends the inference and the flush (roadmap item 1260).
    #[test]
    fn the_root_s_flush_admits_nothing_after_its_empty_clause() {
        let mut s = Sig::new();
        let na = s.ind("a");
        let [a, z] = ["A", "Z"].map(|n| s.class(n));
        let run = DlRun::new(false, Default::default());
        let (ix, mut st) = stop_store(s, z, na, (vec![a], vec![]), (vec![], vec![a]), &run);
        let mut out = AfterBottom {
            run: &run,
            bottom: false,
            after: 0,
        };
        let n = flush(&ix, &mut st, &mut out, 100);
        assert!(out.bottom, "the empty clause waits on the root's list");
        assert_eq!(
            (n, out.after),
            (2, 0),
            "clauses and admissions at the empty clause"
        );
    }

    /// The empty clause that the root derives from the first union of a product's last step
    /// of more than 4,096 unions, which the step derives as it makes them, ends the step,
    /// which admits nothing after it (roadmap item 1260).
    #[test]
    fn an_empty_clause_ends_a_streamed_product() {
        let mut s = Sig::new();
        let na = s.ind("a");
        let bs: Vec<Ex> = (0..6000).map(|i| s.class(&format!("B{i}"))).collect();
        let (ix, _) = probe_ix(s);
        let run = DlRun::new(false, Default::default());
        let side = root_sides(&ix, &run, na);
        let mut list = vec![side(BOTTOM)];
        list.extend(bs.iter().map(|&b| side(b)));
        let mut found = Found::default();
        found.root = true;
        found.products(vec![list], (Vec::new(), Vec::new()));
        let mut st = State {
            init: true,
            ..State::default()
        };
        ds(&mut st);
        let mut out = AfterBottom {
            run: &run,
            bottom: false,
            after: 0,
        };
        super::super::dl_rules::drain_with(&ix, &mut st, found, &mut out, &RootDerive);
        assert!(out.bottom, "the empty clause waits on the root's list");
        assert_eq!(out.after, 0, "admissions after the empty clause");
        assert!(!st.interrupted);
    }

    #[test]
    fn a_context_makes_no_ground_clause_with_a_body_from_its_markers() {
        // the markers A(a) → A(a) and B(a) → B(a) and A ⊓ B ⊑ H: Hyper at a would give
        // A(a) ∧ B(a) → H(a), a ground clause with a body, which the restriction on ground
        // inferences leaves out
        let mut s = Sig::new();
        let na = s.ind("a");
        let [a, b, h, z] = ["A", "B", "H", "Z"].map(|n| s.class(n));
        s.dl.clauses.push((vec![a, b], vec![h]));
        let cs = probe_flush(
            s,
            |_| z,
            |ix, _| {
                let u = c(na, ix);
                vec![
                    (vec![XLit::Atom(a, u)], vec![XLit::Atom(a, u)]),
                    (vec![XLit::Atom(b, u)], vec![XLit::Atom(b, u)]),
                ]
            },
        );
        let made = cs.iter().any(|(bd, hd)| {
            bd.len() == 2 && hd.iter().any(|l| matches!(l, XLit::Atom(k, _) if *k == h))
        });
        assert!(!made, "{cs:?}");
    }

    #[test]
    fn a_disjoint_role_clash_over_x_keeps_its_ground_condition() {
        // A(a) → s(a, x) and ⊤ → t(a, x) with s and t disjoint: the Hyper binds y to x, so
        // it is no ground inference, and A(a) → ⊥ is made with the restriction on
        let mut s = Sig::new();
        let na = s.ind("a");
        let [a, z] = ["A", "Z"].map(|n| s.class(n));
        let r = s.role("s");
        let t = s.role("t");
        s.dl.rdis
            .push(crate::classify::index::role_disjoint_pair(r, t));
        let cs = probe_flush(
            s,
            |_| z,
            |ix, _| {
                let u = c(na, ix);
                vec![
                    (vec![XLit::Atom(a, u)], vec![XLit::Role(r, u, RTerm::X)]),
                    (vec![], vec![XLit::Role(t, u, RTerm::X)]),
                ]
            },
        );
        assert!(
            cs.iter().any(|(bd, hd)| hd.is_empty()
                && bd.len() == 1
                && matches!(bd[0], XLit::Atom(k, _) if k == a)),
            "{cs:?}"
        );
    }

    #[test]
    fn an_equality_over_a_successor_term_keeps_its_ground_condition() {
        // A(a) → f(x) ≈ u and ⊤ → B(f(x)): the equality holds x, so Eq is no ground
        // inference, and A(a) → B(u) is made with the restriction on
        let mut s = Sig::new();
        let na = s.ind("a");
        let nu = s.ind("u");
        let [a, b, k, z] = ["A", "B", "K", "Z"].map(|n| s.class(n));
        let r = s.role("r");
        let e = s.some_h(r, k);
        let cs = probe_flush(
            s,
            |_| z,
            |ix, _| {
                let (ua, uu) = (c(na, ix), c(nu, ix));
                vec![
                    (vec![XLit::Atom(a, ua)], vec![XLit::Eq(RTerm::Fx(e), uu)]),
                    (vec![], vec![XLit::Atom(b, RTerm::Fx(e))]),
                ]
            },
        );
        assert!(
            cs.iter().any(|(bd, hd)| {
                bd.len() == 1
                    && matches!(bd[0], XLit::Atom(k, _) if k == a)
                    && matches!(hd.as_slice(), [XLit::Atom(k, RTerm::C(_))] if *k == b)
            }),
            "{cs:?}"
        );
    }

    #[test]
    fn the_root_discharges_a_ground_body_by_join() {
        // ⊤ → A(a) and A(a) → D(a) in the root, as Pred along an edge over a constant
        // leaves a successor's marker in the body: Join gives ⊤ → D(a), which has no body
        // and so passes the restriction on ground inferences
        let mut s = Sig::new();
        let na = s.ind("a");
        let [a, dd] = ["A", "D"].map(|n| s.class(n));
        let cs = probe_flush(
            s,
            |root| root,
            |ix, _| {
                let u = c(na, ix);
                vec![
                    (vec![], vec![XLit::Atom(a, u)]),
                    (vec![XLit::Atom(a, u)], vec![XLit::Atom(dd, u)]),
                ]
            },
        );
        assert!(
            cs.iter()
                .any(|(bd, hd)| bd.is_empty()
                    && matches!(hd.as_slice(), [XLit::Atom(k, _)] if *k == dd)),
            "{cs:?}"
        );
    }

    /// A context of the class `at`, or the root, seeded with `seeds` and flushed, with its
    /// live clauses in general form. o is the greater constant of o and p.
    fn flushed_tautologies(at_root: bool) -> Vec<(Vec<XLit>, Vec<XLit>)> {
        let mut s = Sig::new();
        let np = s.ind("p");
        let no = s.ind("o");
        let [a, cc, g, z] = ["A", "C", "G", "Z"].map(|n| s.class(n));
        let root = s.it.fresh_class();
        s.dl.root = Some(root);
        s.ax.dl = Some(Box::new(std::mem::take(&mut s.dl)));
        let ix = Index::build(&s.ax, &mut s.it, None, &|| false).unwrap();
        let run = DlRun::new(false, Default::default());
        let mut out = Probe {
            run: &run,
            sent: Vec::new(),
            mine: Vec::new(),
        };
        let (o, p) = (c(no, &ix), c(np, &ix));
        assert!(Rooted::a_gt(o, p));
        let inv = inv_of(&ix, dix(&ix));
        let l = |v: XLit| match run.lits.lit(v, inv) {
            Made::Lit(l) => l,
            _ => panic!("a literal"),
        };
        let mut st = State {
            init: true,
            ..State::default()
        };
        if at_root {
            ds(&mut st).root.get_or_insert_with(Box::default);
        }
        let seeds = [
            // Join on A(o) gives ⊤ → o ≈ p ∨ o ≉ p
            (vec![], vec![XLit::Atom(a, o), XLit::Eq(o, p)]),
            (vec![XLit::Atom(a, o)], vec![XLit::Ne(o, p)]),
            // Join on A(o) gives G(p) → C(o) ∨ G(p)
            (
                vec![XLit::Atom(g, p)],
                vec![XLit::Atom(a, o), XLit::Atom(cc, o)],
            ),
            (vec![XLit::Atom(a, o)], vec![XLit::Atom(g, p)]),
        ];
        for (b, h) in seeds {
            ds(&mut st).store.add(Clause::new(
                b.into_iter().map(l).collect(),
                h.into_iter().map(l).collect(),
            ));
        }
        if at_root {
            flush(&ix, &mut st, &mut out, 1000);
        } else {
            super::super::dl_rules::flush(&ix, z, &mut st, &mut out, 1000);
        }
        let x = dl(&st).unwrap();
        x.store
            .live_clauses()
            .map(|s| {
                let v = |ls: &[Lit]| ls.iter().map(|&l| run.lits.view(l, inv)).collect();
                (v(s.c.body()), v(s.c.head()))
            })
            .collect()
    }

    #[test]
    fn a_ground_tautology_is_no_clause() {
        // Elim drops Γ ∧ A → Δ ∨ A and Γ → Δ ∨ s ≈ t ∨ s ≉ t whatever their literals, in
        // the root and in every other context, with counting off
        for at_root in [true, false] {
            let kept = flushed_tautologies(at_root);
            assert!(
                kept.iter().any(|(b, _)| b.is_empty()),
                "the seeds are kept, root {at_root}"
            );
            for (b, h) in &kept {
                assert!(
                    !h.iter().any(|l| b.contains(l)),
                    "{b:?} → {h:?} is a tautology, root {at_root}"
                );
            }
            for (b, h) in &kept {
                assert!(
                    !h.iter()
                        .any(|&e| matches!(e, XLit::Eq(s, t) if h.contains(&XLit::Ne(s, t)))),
                    "{b:?} → {h:?} is a tautology, root {at_root}"
                );
            }
        }
    }

    #[test]
    fn a_maximal_equality_to_a_constant_registers_for_it() {
        // {o} ⊑ {p} with o above p gives the root ⊤ → o ≈ p. A context whose only clause is
        // ⊤ → x ≈ o takes it, as the journal's r-Pred gives every context a root clause
        // without a body, and Eq gives it ⊤ → x ≈ p
        let mut s = Sig::new();
        let np = s.ind("p");
        let no = s.ind("o");
        let z = s.class("Z");
        s.sub(no, np);
        let d = saturate_after(s, &[z], Some(z), |ix, _| {
            vec![(vec![], vec![XLit::Eq(RTerm::X, c(no, ix))])]
        });
        let (o, p) = (c(no, &d.ix), c(np, &d.ix));
        assert!(Rooted::a_gt(o, p));
        let has = |h: XLit| {
            d.clauses_of(z)
                .iter()
                .any(|(b, hs)| b.is_empty() && hs == &vec![h])
        };
        assert!(has(XLit::Eq(RTerm::X, o)), "the seed is kept");
        assert!(has(XLit::Eq(RTerm::X, p)), "{:?}", d.clauses_of(z));
    }

    #[test]
    fn stored_fact_adds_zero_padding_bytes() {
        // Stored::fact: bool must fit inside existing struct padding (0 B growth vs 1291).
        assert_eq!(
            std::mem::size_of::<super::super::dl_clause::Stored>(),
            64,
            "Stored should stay 64 bytes with fact: bool in existing padding"
        );
    }

    #[test]
    fn exact_root_unit_provenance_and_duplicate_marking() {
        let mut s = Sig::new();
        let na = s.ind("a");
        let [a, b, g, z] = ["A", "B", "G", "Z"].map(|n| s.class(n));
        let (ix, _) = probe_ix(s);
        let inv = inv_of(&ix, dix(&ix));
        let RTerm::C(u) = c(na, &ix) else {
            unreachable!()
        };

        // 1. Switch OFF: even an exact root unit does not acquire `fact = true`.
        {
            let run = DlRun::new(false, Default::default()).with_shared_facts(false);
            let mut out = Probe {
                run: &run,
                sent: Vec::new(),
                mine: Vec::new(),
            };
            let la = atom(&ix, &out, a, u);
            let cid = run.table.push(Clause::new(Vec::new(), vec![la]));
            let mut st = State {
                init: true,
                ..State::default()
            };
            assert!(rpred_c(&ix, &mut st, cid, &mut out));
            let x = dl(&st).unwrap();
            assert_eq!(x.store.clauses.len(), 1);
            assert!(!x.store.clauses[0].fact);
        }

        // 2. Switch ON: exact root unit acquires `fact = true`; disjunctive root clause
        //    and conditional unit do NOT; pre-existing live exact duplicate (both queued
        //    and already processed) is marked `fact = true` in place with zero byte growth.
        for already_processed in [false, true] {
            let run = DlRun::new(false, Default::default()).with_shared_facts(true);
            let mut out = Probe {
                run: &run,
                sent: Vec::new(),
                mine: Vec::new(),
            };
            let la = atom(&ix, &out, a, u);
            let lb = atom(&ix, &out, b, u);
            let lg = atom(&ix, &out, g, u);
            let mut st = State {
                init: true,
                ..State::default()
            };
            // Seed a local copy of `→ A(u)` (`fact = false`) and a conditional `G(u) → B(u)`.
            assert!(
                ds(&mut st)
                    .store
                    .add_parts_admitted(vec![], vec![la], &mut out)
            );
            assert!(
                ds(&mut st)
                    .store
                    .add_parts_admitted(vec![lg], vec![lb], &mut out)
            );
            assert!(!dl(&st).unwrap().store.clauses[0].fact);
            assert!(!dl(&st).unwrap().store.clauses[1].fact);

            if already_processed {
                super::super::dl_rules::flush(&ix, z, &mut st, &mut out, 100);
                assert!(dl(&st).unwrap().store.clauses[0].done);
            }

            let store_bytes_before = dl(&st).unwrap().store.bytes();
            let cid_unit = run.table.push(Clause::new(Vec::new(), vec![la]));
            assert!(rpred_c(&ix, &mut st, cid_unit, &mut out));
            assert_eq!(
                dl(&st).unwrap().store.bytes(),
                store_bytes_before,
                "duplicate unit marking must allocate zero store bytes"
            );
            assert!(
                dl(&st).unwrap().store.clauses[0].fact,
                "live exact duplicate unit must be marked fact=true (processed={already_processed})"
            );
            assert!(
                !dl(&st).unwrap().store.clauses[1].fact,
                "conditional unit must never become fact=true"
            );

            // A disjunctive empty-body root clause `→ B(u) ∨ G(u)` stays `fact = false`.
            let cid_disj = run.table.push(Clause::new(Vec::new(), vec![lb, lg]));
            assert!(rpred_c(&ix, &mut st, cid_disj, &mut out));
            let disj_clause = dl(&st)
                .unwrap()
                .store
                .live_clauses()
                .find(|cl| cl.c.body().is_empty() && cl.c.head().len() == 2)
                .expect("disjunctive root clause stored");
            assert!(
                !disj_clause.fact,
                "disjunctive root fact must NOT acquire unit-only fact=true"
            );
            assert!(
                dl(&st).unwrap().store.scan_bytes() == dl(&st).unwrap().store.bytes(),
                "store owned_bytes must stay exact"
            );
            let _ = inv;
        }

        // 3. A unit that the context derived and sent by Pred before the root delivered it.
        //    The root's delivery gives the stored copy the root's table id, so the late
        //    replays by `dedge` and `back` forward it under that id, and a predecessor takes
        //    it once from the root and the forwarders together in either order (item 1061).
        //    Forwarding off is the Pred control, which keeps the local id.
        {
            let mut s = Sig::new();
            let na = s.ind("a");
            let [a, p, q, t, z] = ["A", "P", "Q", "T", "Z"].map(|n| s.class(n));
            let r = s.role("r");
            let e = s.some_h(r, a);
            let (ix, _) = probe_ix(s);
            let RTerm::C(u) = c(na, &ix) else {
                unreachable!()
            };
            for forward in [false, true] {
                let run = DlRun::new(false, Default::default())
                    .with_shared_facts(true)
                    .with_forward_facts(forward);
                let mut out = Probe {
                    run: &run,
                    sent: Vec::new(),
                    mine: Vec::new(),
                };
                let la = atom(&ix, &out, a, u);
                let mut st = State {
                    init: true,
                    ..State::default()
                };
                // the early predecessor p makes the context send its local unit by Pred
                assert!(super::super::dl_rules::dedge(
                    &ix, z, &mut st, p, e, &mut out
                ));
                assert!(
                    ds(&mut st)
                        .store
                        .add_parts_admitted(vec![], vec![la], &mut out)
                );
                super::super::dl_rules::flush(&ix, z, &mut st, &mut out, 100);
                let local_cid = out
                    .sent
                    .iter()
                    .find_map(|&(to, m)| match m {
                        Concl::PredC(from, cid)
                            if to == p && from == z && run.table.get(cid).head() == [la] =>
                        {
                            Some(cid)
                        }
                        _ => None,
                    })
                    .expect("the local unit goes to p by Pred");
                let unit = |st: &State| {
                    let x = dl(st).unwrap();
                    let live: Vec<_> = x
                        .store
                        .live_clauses()
                        .filter(|cl| cl.c.body().is_empty() && cl.c.head() == [la])
                        .map(|cl| (cl.fact, cl.sent))
                        .collect();
                    assert_eq!(live.len(), 1, "one live copy of → A(a)");
                    live[0]
                };
                assert_eq!(unit(&st), (false, Some(local_cid)));
                let root_cid = run.table.push(Clause::new(Vec::new(), vec![la]));
                assert_ne!(root_cid, local_cid);
                assert!(rpred_c(&ix, &mut st, root_cid, &mut out));
                super::super::dl_rules::flush(&ix, z, &mut st, &mut out, 100);
                assert_eq!(
                    unit(&st),
                    (true, Some(if forward { root_cid } else { local_cid })),
                    "forward={forward}: the root's delivery sets the id the unit goes up by"
                );
                // late predecessors through both replay paths
                out.sent.clear();
                assert!(super::super::dl_rules::dedge(
                    &ix, z, &mut st, q, e, &mut out
                ));
                super::super::dl_rules::back(&ix, z, &mut st, t, r, &mut out);
                let mut forwarded = Vec::new();
                for late in [q, t] {
                    let copies: Vec<Concl> = out
                        .sent
                        .iter()
                        .filter(|&&(to, m)| {
                            to == late
                                && match m {
                                    Concl::RPred(cid) | Concl::PredC(_, cid) => {
                                        run.table.get(cid).head() == [la]
                                    }
                                    _ => false,
                                }
                        })
                        .map(|&(_, m)| m)
                        .collect();
                    assert!(
                        !copies.is_empty(),
                        "forward={forward}: the late predecessor {late} takes → A(a)"
                    );
                    for m in copies {
                        if forward {
                            assert!(
                                matches!(m, Concl::RPred(cid) if cid == root_cid),
                                "forward={forward}: {late} takes the root's id, not {m:?}"
                            );
                            forwarded.push(root_cid);
                        } else {
                            assert!(
                                matches!(m, Concl::PredC(from, cid) if from == z && cid == local_cid),
                                "forward={forward}: {late} takes Pred, not {m:?}"
                            );
                        }
                    }
                }
                if !forward {
                    continue;
                }
                // a recipient takes the root's direct delivery and a forwarded copy once, in
                // either order
                for direct_first in [true, false] {
                    let mut rc = State {
                        init: true,
                        ..State::default()
                    };
                    let order = if direct_first {
                        [root_cid, forwarded[0]]
                    } else {
                        [forwarded[0], root_cid]
                    };
                    let mut taken = 0;
                    for cid in order {
                        if rpred_c(&ix, &mut rc, cid, &mut out) {
                            taken += 1;
                        }
                    }
                    assert_eq!(taken, 1, "direct first {direct_first}: one root delivery");
                    assert!(unit(&rc).0, "direct first {direct_first}");
                }
            }
        }
    }

    #[test]
    fn a_fact_of_the_root_alone_gives_no_inference_in_another_context() {
        // A ⊑ B: a certified root unit A(u) produces no local B(u) when shared_facts is ON,
        // and DOES produce B(u) when shared_facts is OFF or when A(u) is a local clause.
        for (shared_on, via_rpred, want_b) in [
            (true, true, false),
            (false, true, true),
            (true, false, true),
        ] {
            let mut s = Sig::new();
            let na = s.ind("a");
            let [a, b, z] = ["A", "B", "Z"].map(|n| s.class(n));
            s.sub(a, b);
            let (ix, _) = probe_ix(s);
            let run = DlRun::new(false, Default::default()).with_shared_facts(shared_on);
            let mut out = Probe {
                run: &run,
                sent: Vec::new(),
                mine: Vec::new(),
            };
            let RTerm::C(u) = c(na, &ix) else {
                unreachable!()
            };
            let la = atom(&ix, &out, a, u);
            let lb = atom(&ix, &out, b, u);
            let mut st = State {
                init: true,
                ..State::default()
            };
            if via_rpred {
                let cid = run.table.push(Clause::new(Vec::new(), vec![la]));
                rpred_c(&ix, &mut st, cid, &mut out);
            } else {
                ds(&mut st).store.add(Clause::new(Vec::new(), vec![la]));
            }
            super::super::dl_rules::flush(&ix, z, &mut st, &mut out, 100);
            assert!(!dl(&st).unwrap().given_fact, "given_fact cleared on exit");
            let has_b = dl(&st)
                .unwrap()
                .store
                .live_clauses()
                .any(|cl| cl.c.body().is_empty() && cl.c.head() == [lb]);
            assert_eq!(
                has_b, want_b,
                "shared_on={shared_on}, via_rpred={via_rpred}"
            );
        }
    }

    #[test]
    fn two_root_units_suppress_unit_conclusions_but_keep_mixed_multihead_and_bottom() {
        // Test:
        // - A ⊓ B ⊑ C (conj_of) -> unit C(u) suppressed for root+root (both orders), kept for mixed.
        // - by_body Horn `A ∧ B → H` -> unit H(u) suppressed for root+root, kept for mixed.
        // - by_body Disj `A ∧ B → D1 ∨ D2` -> multihead ALWAYS kept locally (Astra #2).
        // - A ⊓ E ⊑ ⊥ (disjoint_of) -> bottom ALWAYS kept locally (Astra #2).
        for (a_root, b_root, swap_order) in [
            (true, true, false),
            (true, true, true),
            (true, false, false),
            (false, true, false),
        ] {
            let mut s = Sig::new();
            let na = s.ind("a");
            let [a, b, cc, hh, d1, d2, z] =
                ["A", "B", "C", "H", "D1", "D2", "Z"].map(|n| s.class(n));
            let ab = s.it.conj(a, b);
            s.sub(ab, cc);
            s.dl.clauses.push((vec![a, b], vec![hh]));
            s.dl.clauses.push((vec![a, b], vec![d1, d2]));
            let (ix, _) = probe_ix(s);
            let run = DlRun::new(false, Default::default()).with_shared_facts(true);
            let mut out = Probe {
                run: &run,
                sent: Vec::new(),
                mine: Vec::new(),
            };
            let RTerm::C(u) = c(na, &ix) else {
                unreachable!()
            };
            let la = atom(&ix, &out, a, u);
            let lb = atom(&ix, &out, b, u);
            let lc = atom(&ix, &out, cc, u);
            let lh = atom(&ix, &out, hh, u);
            let ld1 = atom(&ix, &out, d1, u);
            let ld2 = atom(&ix, &out, d2, u);
            let mut st = State {
                init: true,
                ..State::default()
            };
            let add_one = |st: &mut State, out: &mut Probe<'_>, lit: Lit, as_root: bool| {
                if as_root {
                    let cid = run.table.push(Clause::new(Vec::new(), vec![lit]));
                    rpred_c(&ix, st, cid, out);
                } else {
                    ds(st).store.add(Clause::new(Vec::new(), vec![lit]));
                }
            };
            if swap_order {
                add_one(&mut st, &mut out, lb, b_root);
                super::super::dl_rules::flush(&ix, z, &mut st, &mut out, 100);
                add_one(&mut st, &mut out, la, a_root);
            } else {
                add_one(&mut st, &mut out, la, a_root);
                super::super::dl_rules::flush(&ix, z, &mut st, &mut out, 100);
                add_one(&mut st, &mut out, lb, b_root);
            }
            super::super::dl_rules::flush(&ix, z, &mut st, &mut out, 100);
            let has_unit = |l: Lit| {
                dl(&st)
                    .unwrap()
                    .store
                    .live_clauses()
                    .any(|cl| cl.c.body().is_empty() && cl.c.head() == [l])
            };
            let has_disj = dl(&st).unwrap().store.live_clauses().any(|cl| {
                cl.c.body().is_empty()
                    && cl.c.head().len() == 2
                    && cl.c.head().contains(&ld1)
                    && cl.c.head().contains(&ld2)
            });
            let both_root = a_root && b_root;
            assert_eq!(
                has_unit(lc),
                !both_root,
                "conj_of C(u): a_root={a_root}, b_root={b_root}, swap={swap_order}"
            );
            assert_eq!(
                has_unit(lh),
                !both_root,
                "by_body Horn H(u): a_root={a_root}, b_root={b_root}, swap={swap_order}"
            );
            assert!(
                has_disj,
                "by_body multihead D1(u) ∨ D2(u) must stay local: a_root={a_root}, b_root={b_root}"
            );
        }

        // Disjoint root units keep bottom locally.
        let mut s = Sig::new();
        let na = s.ind("a");
        let [a, e, z] = ["A", "E", "Z"].map(|n| s.class(n));
        s.ax.disjoint.push(vec![a, e]);
        let (ix, _) = probe_ix(s);
        let run = DlRun::new(false, Default::default()).with_shared_facts(true);
        let mut out = Probe {
            run: &run,
            sent: Vec::new(),
            mine: Vec::new(),
        };
        let RTerm::C(u) = c(na, &ix) else {
            unreachable!()
        };
        let mut st = State {
            init: true,
            ..State::default()
        };
        for cl in [a, e] {
            let cid = run
                .table
                .push(Clause::new(Vec::new(), vec![atom(&ix, &out, cl, u)]));
            rpred_c(&ix, &mut st, cid, &mut out);
        }
        super::super::dl_rules::flush(&ix, z, &mut st, &mut out, 100);
        assert!(
            out.mine.contains(&Concl::Sub(BOTTOM)),
            "disjoint root units must still derive bottom locally"
        );
    }

    #[test]
    fn a_conclusion_with_an_unregistered_constant_stays_local() {
        // Root unit N_v(u) (nominal v != u) derives `v ≈ u`. If the context is NOT
        // registered for v, `v ≈ u` must stay local; if v IS registered, it is suppressed.
        for pre_register_v in [false, true] {
            let mut s = Sig::new();
            let na = s.ind("a");
            let nb = s.ind("b");
            let z = s.class("Z");
            let (ix, _) = probe_ix(s);
            let run = DlRun::new(false, Default::default()).with_shared_facts(true);
            let mut out = Probe {
                run: &run,
                sent: Vec::new(),
                mine: Vec::new(),
            };
            let RTerm::C(u) = c(na, &ix) else {
                unreachable!()
            };
            let RTerm::C(v) = c(nb, &ix) else {
                unreachable!()
            };
            let mut st = State {
                init: true,
                ..State::default()
            };
            if pre_register_v {
                rst(&mut st, &out).edged.insert(v);
            }
            let nv_u = atom(&ix, &out, nb, u);
            let cid = run.table.push(Clause::new(Vec::new(), vec![nv_u]));
            rpred_c(&ix, &mut st, cid, &mut out);
            super::super::dl_rules::flush(&ix, z, &mut st, &mut out, 100);
            let Made::Lit(eq_uv) = lit(&ix, &out, XLit::Eq(RTerm::C(u), RTerm::C(v))) else {
                unreachable!()
            };
            let has_eq = dl(&st)
                .unwrap()
                .store
                .live_clauses()
                .any(|cl| cl.c.body().is_empty() && cl.c.head() == [eq_uv]);
            assert_eq!(has_eq, !pre_register_v, "pre_register_v={pre_register_v}");
        }
    }

    #[test]
    fn root_equality_rewrites_no_root_unit_but_rewrites_local_premise() {
        // u ≈ v (u > v) and A(u): both root -> A(v) suppressed (both orders);
        // mixed (one local) -> A(v) derived locally.
        for (eq_root, a_root, eq_first) in [
            (true, true, true),
            (true, true, false),
            (true, false, true),
            (false, true, false),
        ] {
            let mut s = Sig::new();
            let nv = s.ind("v");
            let nu = s.ind("u");
            let [a, z] = ["A", "Z"].map(|n| s.class(n));
            let (ix, _) = probe_ix(s);
            let run = DlRun::new(false, Default::default()).with_shared_facts(true);
            let mut out = Probe {
                run: &run,
                sent: Vec::new(),
                mine: Vec::new(),
            };
            let RTerm::C(u) = c(nu, &ix) else {
                unreachable!()
            };
            let RTerm::C(v) = c(nv, &ix) else {
                unreachable!()
            };
            assert!(u > v);
            let Made::Lit(eq_uv) = lit(&ix, &out, XLit::Eq(RTerm::C(u), RTerm::C(v))) else {
                unreachable!()
            };
            let au = atom(&ix, &out, a, u);
            let av = atom(&ix, &out, a, v);
            let mut st = State {
                init: true,
                ..State::default()
            };
            // Pre-register v when A(u) arrives first so `routable_unit` sees both u and v.
            rst(&mut st, &out).edged.insert(v);
            let push = |st: &mut State, out: &mut Probe<'_>, l: Lit, as_root: bool| {
                if as_root {
                    let cid = run.table.push(Clause::new(Vec::new(), vec![l]));
                    rpred_c(&ix, st, cid, out);
                } else {
                    ds(st).store.add(Clause::new(Vec::new(), vec![l]));
                }
            };
            if eq_first {
                push(&mut st, &mut out, eq_uv, eq_root);
                super::super::dl_rules::flush(&ix, z, &mut st, &mut out, 100);
                push(&mut st, &mut out, au, a_root);
            } else {
                push(&mut st, &mut out, au, a_root);
                super::super::dl_rules::flush(&ix, z, &mut st, &mut out, 100);
                push(&mut st, &mut out, eq_uv, eq_root);
            }
            super::super::dl_rules::flush(&ix, z, &mut st, &mut out, 100);
            let has_av = dl(&st)
                .unwrap()
                .store
                .live_clauses()
                .any(|cl| cl.c.body().is_empty() && cl.c.head() == [av]);
            assert_eq!(
                has_av,
                !(eq_root && a_root),
                "eq_root={eq_root}, a_root={a_root}, eq_first={eq_first}"
            );
        }
    }

    #[test]
    fn pred_to_non_root_predecessor_preserved_and_to_root_omitted_for_root_unit() {
        // Gap G6: a certified root unit in a successor is STILL sent via PredC to a non-root
        // predecessor (both live and late via dedge), and kept in `store.preds`; only sends
        // back to the root itself (which already holds the unit) are omitted. With item
        // 1061's forwarding the unit goes to the non-root predecessor as the root's own
        // delivery under the root's table id, and forwarding off is the Pred control.
        for forward in [false, true] {
            let mut s = Sig::new();
            let na = s.ind("a");
            let [a, p, z] = ["A", "P", "Z"].map(|n| s.class(n));
            let r = s.role("r");
            let e = s.some_h(r, a);
            let (ix, root) = probe_ix(s);
            let run = DlRun::new(false, Default::default())
                .with_shared_facts(true)
                .with_forward_facts(forward);
            let mut out = Probe {
                run: &run,
                sent: Vec::new(),
                mine: Vec::new(),
            };
            let RTerm::C(u) = c(na, &ix) else {
                unreachable!()
            };
            let la = atom(&ix, &out, a, u);
            let mut st = State {
                init: true,
                ..State::default()
            };
            // Register both `root` and non-root predecessor `p` before processing the unit.
            assert!(super::super::dl_rules::dedge(
                &ix, z, &mut st, root, e, &mut out
            ));
            assert!(super::super::dl_rules::dedge(
                &ix, z, &mut st, p, e, &mut out
            ));
            out.sent.clear();

            let cid_in = run.table.push(Clause::new(Vec::new(), vec![la]));
            rpred_c(&ix, &mut st, cid_in, &mut out);
            super::super::dl_rules::flush(&ix, z, &mut st, &mut out, 100);

            let to_pred = |to: Ex, c: Concl, dest: Ex| {
                to == dest
                    && if forward {
                        matches!(c, Concl::RPred(cid) if cid == cid_in)
                    } else {
                        matches!(c, Concl::PredC(from, _) if from == z)
                    }
            };
            let sent_to_p = out.sent.iter().any(|&(to, c)| to_pred(to, c, p));
            let sent_to_root = out.sent.iter().any(|&(to, c)| {
                to == root
                    && (matches!(c, Concl::PredC(from, _) if from == z)
                        || matches!(c, Concl::RPred(_)))
            });
            assert!(
                sent_to_p,
                "forward={forward}: non-root predecessor must receive the unit for G6"
            );
            assert!(
                !sent_to_root,
                "root itself must not be re-sent its own root unit via PredC"
            );
            assert!(
                !dl(&st).unwrap().store.preds.is_empty(),
                "root unit must remain in store.preds for late non-root predecessors"
            );

            // A late non-root predecessor `a` receives it via dedge replay; root does not.
            out.sent.clear();
            assert!(super::super::dl_rules::dedge(
                &ix, z, &mut st, a, e, &mut out
            ));
            assert!(
                out.sent.iter().any(|&(to, c)| to_pred(to, c, a)),
                "forward={forward}: late non-root predecessor must receive root unit from store.preds"
            );
        }
    }

    /// Item 1396, round 1 of review: in a rooted run that counts, a shared ground clause
    /// that no rooted pair carries asks whether an ordinary edge reaches the successor. That
    /// probe checks the deadline before it reads, charges each entry it reads as Pred's
    /// scan does and checks again after every 256, so a context that holds none of the
    /// candidates neither reads them all uncharged nor runs past a deadline that passes
    /// after the first check.
    #[test]
    fn a_counting_rooted_runs_shared_ground_probe_is_charged_and_polled() {
        use super::super::dl_rules::WORK_READS;
        use std::cell::Cell;

        struct Deadline<'a> {
            run: &'a DlRun,
            work: usize,
            checks: Cell<usize>,
            allow: usize,
        }
        impl Sink for Deadline<'_> {
            fn send(&mut self, _: Ex, _: Concl) {}
            fn me(&mut self, _: Concl) {}
            fn dl(&self) -> &DlRun {
                self.run
            }
            fn worked(&mut self, n: usize) {
                self.work += n;
            }
            fn go_on(&self) -> bool {
                self.checks.set(self.checks.get() + 1);
                self.checks.get() <= self.allow
            }
        }

        // four times the poll period of 256 entries
        let n = 1_024usize;
        for allow in [usize::MAX, 1] {
            let mut s = Sig::new();
            s.dl.counting = true;
            let nb = s.ind("b");
            let [b, y, z] = ["B", "Y", "Z"].map(|n| s.class(n));
            let (mut ix, _) = probe_ix(s);
            {
                let dx = ix.dl.as_deref_mut().unwrap();
                assert!(dx.counting && dx.root.is_some());
                assert!(!dx.of_hyp.contains_key(&y));
                let cands = (100_000..100_000 + n as Ex).collect();
                dx.by_succ_mut().insert(y, cands);
            }
            let run = DlRun::new(false, Default::default()).with_shared_facts(true);
            let mut out = Deadline {
                run: &run,
                work: 0,
                checks: Cell::new(0),
                allow,
            };
            let RTerm::C(ub) = c(nb, &ix) else {
                unreachable!()
            };
            let lb = atom(&ix, &out, b, ub);
            let cid = run.table.push(Clause::new(Vec::new(), vec![lb]));
            let mut st = State {
                init: true,
                ..State::default()
            };
            let done = super::super::dl_rules::pred_c(&ix, z, &mut st, y, cid, &mut out);
            // the probe is charged for the entries it read, all of them when nothing
            // stops it and the first poll period of 256 when the deadline refuses there
            let read = if allow == usize::MAX { n } else { 256 };
            assert_eq!(
                out.work,
                read / WORK_READS,
                "the probe is charged, allow {allow}"
            );
            if allow == usize::MAX {
                assert!(done);
                assert!(!st.interrupted);
                assert!(
                    out.checks.get() > n / 256,
                    "the probe checks the bounds as it reads"
                );
            } else {
                assert!(!done, "a refused probe takes no clause");
                assert!(out.checks.get() >= 2, "the probe checks the deadline");
                assert!(st.interrupted, "the deadline interrupts the context");
            }
        }
    }

    /// Item 1396, round 2 of review: the rooted shared ground probe charges only the
    /// entries it reads and keeps the order of explicit edges first, so an eligible edge
    /// found early is not charged for the long tail behind it. Under a counting bound
    /// tighter than that tail's charge, an early hit still answers.
    #[test]
    fn a_counting_rooted_probe_that_hits_early_is_charged_only_for_what_it_reads() {
        use std::cell::Cell;

        struct Capped<'a> {
            run: &'a DlRun,
            work: usize,
            cap: usize,
            checks: Cell<usize>,
        }
        impl Sink for Capped<'_> {
            fn send(&mut self, _: Ex, _: Concl) {}
            fn me(&mut self, _: Concl) {}
            fn dl(&self) -> &DlRun {
                self.run
            }
            fn worked(&mut self, n: usize) {
                self.work += n;
            }
            fn go_on(&self) -> bool {
                self.checks.set(self.checks.get() + 1);
                self.work < self.cap
            }
        }

        // a tail of 1,024 candidates, whose full charge of 64 passes the cap of 1
        let n = 1_024usize;
        // the first unit candidate held, or an explicit edge beside unheld candidates
        // that all sort before it
        for explicit in [false, true] {
            let mut s = Sig::new();
            s.dl.counting = true;
            let nb = s.ind("b");
            let [b, y, z] = ["B", "Y", "Z"].map(|n| s.class(n));
            let (mut ix, _) = probe_ix(s);
            {
                let dx = ix.dl.as_deref_mut().unwrap();
                assert!(dx.counting && dx.root.is_some());
                assert!(!dx.of_hyp.contains_key(&y));
                let cands = (100_000..100_000 + n as Ex).collect();
                dx.by_succ_mut().insert(y, cands);
            }
            let run = DlRun::new(false, Default::default()).with_shared_facts(true);
            let mut out = Capped {
                run: &run,
                work: 0,
                cap: 1,
                checks: Cell::new(0),
            };
            let RTerm::C(ub) = c(nb, &ix) else {
                unreachable!()
            };
            let lb = atom(&ix, &out, b, ub);
            let cid = run.table.push(Clause::new(Vec::new(), vec![lb]));
            let mut st = State {
                init: true,
                ..State::default()
            };
            if explicit {
                ds(&mut st).insert_edge(200_000, y);
            } else {
                st.subs.insert(100_000);
            }
            let done = super::super::dl_rules::pred_c(&ix, z, &mut st, y, cid, &mut out);
            assert!(done, "the early hit takes the clause, explicit {explicit}");
            assert!(!st.interrupted, "explicit {explicit}");
            // the probe read one entry, which charges nothing, and `derive` charges the
            // clause it takes as one conclusion, where a charge of the tail would add 64
            assert_eq!(out.work, 1, "explicit {explicit}");
            assert_eq!(
                dl(&st).map(|x| x.scan_reads()),
                Some(1),
                "the one read is carried, explicit {explicit}"
            );
            assert!(out.checks.get() >= 1, "the probe checks before it reads");
        }
    }

    #[test]
    fn constants_only_clauses_emit_once_and_honor_edge_eligibility_and_bottom() {
        // D4: constants-only clauses emit at most once per successor across multiple rooted
        // edges and ordinary/rooted transitions; markers are skipped; cache-before-edge
        // replays on the first eligible edge; empty clause still delivers bottom.
        let mut s = Sig::new();
        let na = s.ind("a");
        let nb = s.ind("b");
        let [a, b, z] = ["A", "B", "Z"].map(|n| s.class(n));
        let r = s.role("r");
        let r2 = s.role("r2");
        let e1 = s.some_h(r, a);
        let e2 = s.some_h(r2, a);
        let e_nom = s.some_h(r, na);
        let (ix, _) = probe_ix(s);
        let dx = dix(&ix);
        assert!(
            super::super::dl_rules::into_nominal(&ix, e_nom).is_some(),
            "e_nom must be an into_nominal existential"
        );
        assert!(
            super::super::dl_rules::into_nominal(&ix, e1).is_none()
                && super::super::dl_rules::into_nominal(&ix, e2).is_none()
        );
        let w = dx.hyp[&e1];
        let w_nom = ix.head(e_nom).succ;
        let run = DlRun::new(false, Default::default()).with_shared_facts(true);
        let mut out = Probe {
            run: &run,
            sent: Vec::new(),
            mine: Vec::new(),
        };
        let RTerm::C(ua) = c(na, &ix) else {
            unreachable!()
        };
        let RTerm::C(ub) = c(nb, &ix) else {
            unreachable!()
        };
        let la = atom(&ix, &out, a, ua);
        let lb = atom(&ix, &out, b, ub);

        // 1. Cache-before-edge: clause arrives with NO eligible edge -> cached, 0 work!
        let mut st = State {
            init: true,
            ..State::default()
        };
        let cid_unit = run.table.push(Clause::new(Vec::new(), vec![lb]));
        let cid_marker = run.table.push(Clause::new(vec![la], vec![la]));
        assert!(super::super::dl_rules::pred_c(
            &ix, z, &mut st, w, cid_unit, &mut out
        ));
        assert!(super::super::dl_rules::pred_c(
            &ix, z, &mut st, w, cid_marker, &mut out
        ));
        assert_eq!(
            run.work(),
            0,
            "no eligible edge yet: cached without deriving"
        );

        // 2. First rooted edge `(e1, ua)` to `w`: replays `cid_unit` ONCE, skips marker!
        let mut g = Guard::new(&mut out);
        let mut found = Found::default();
        succ_at(&ix, z, &mut st, e1, ua, &mut found, &mut g);
        drain_admitted(&ix, &mut st, found, &mut g);
        drop(g);
        assert_eq!(
            run.work(),
            1,
            "first eligible edge emits constants-only once and skips marker"
        );

        // 3. Second rooted edge `(e1, ub)` to the same `w`: emits 0 times!
        let mut g = Guard::new(&mut out);
        let mut found = Found::default();
        succ_at(&ix, z, &mut st, e1, ub, &mut found, &mut g);
        drain_admitted(&ix, &mut st, found, &mut g);
        drop(g);
        assert_eq!(
            run.work(),
            1,
            "second rooted edge must not re-emit constants-only clause"
        );

        // 4. New constants-only clause arriving over two edges: emits ONCE!
        let cid_unit2 = run.table.push(Clause::new(Vec::new(), vec![la]));
        assert!(super::super::dl_rules::pred_c(
            &ix, z, &mut st, w, cid_unit2, &mut out
        ));
        assert_eq!(
            run.work(),
            2,
            "pred_c over two edges emits constants-only once"
        );

        // 5. Empty clause `[] → []` still fires and delivers BOTTOM!
        let cid_empty = run.empty();
        assert!(super::super::dl_rules::pred_c(
            &ix, z, &mut st, w, cid_empty, &mut out
        ));
        assert!(
            out.mine.contains(&Concl::Sub(BOTTOM)),
            "empty clause must still deliver bottom under D4"
        );

        // 6. Ordinary -> rooted transition (in default mode 2): once a real ordinary edge
        //    exists to `w`, a subsequent rooted edge `(e1, ua)` to `w` must NOT re-emit.
        super::super::dl_rules::with_late_unit_mode_override(2, || {
            let mut st2 = State {
                init: true,
                ..State::default()
            };
            let run2 = DlRun::new(false, Default::default()).with_shared_facts(true);
            let mut out2 = Probe {
                run: &run2,
                sent: Vec::new(),
                mine: Vec::new(),
            };
            let lb2 = atom(&ix, &out2, b, ub);
            let cid = run2.table.push(Clause::new(Vec::new(), vec![lb2]));
            ds(&mut st2).insert_edge(e1, w);
            assert!(super::super::dl_rules::pred_c(
                &ix, z, &mut st2, w, cid, &mut out2
            ));
            assert_eq!(run2.work(), 1, "ordinary edge emits constants-only once");
            let mut g2 = Guard::new(&mut out2);
            let mut found2 = Found::default();
            succ_at(&ix, z, &mut st2, e1, ua, &mut found2, &mut g2);
            drain_admitted(&ix, &mut st2, found2, &mut g2);
            drop(g2);
            assert_eq!(
                run2.work(),
                1,
                "rooted edge after existing ordinary edge must not re-emit constants-only clause"
            );

            // 7. `into_nominal` existential edge exclusion: an `into_nominal` edge in
            //    `x.edges` or `st.subs` is NOT an eligible ordinary edge and must not emit
            //    in `pred_c` or suppress subsequent replay.
            let mut st_nom = State {
                init: true,
                ..State::default()
            };
            let run_nom = DlRun::new(false, Default::default()).with_shared_facts(true);
            let mut out_nom = Probe {
                run: &run_nom,
                sent: Vec::new(),
                mine: Vec::new(),
            };
            let lb_nom = atom(&ix, &out_nom, b, ub);
            let cid_nom = run_nom.table.push(Clause::new(Vec::new(), vec![lb_nom]));
            ds(&mut st_nom).insert_edge(e_nom, w_nom);
            st_nom.subs.insert(e_nom);
            assert!(
                !super::super::dl_rules::has_eligible_ordinary_edge(&ix, dx, &st_nom, w_nom),
                "into_nominal existential must not count as an eligible ordinary edge"
            );
            assert!(super::super::dl_rules::pred_c(
                &ix,
                z,
                &mut st_nom,
                w_nom,
                cid_nom,
                &mut out_nom
            ));
            assert_eq!(
                run_nom.work(),
                0,
                "pred_c with only an into_nominal edge must not emit constants-only clause"
            );
            // Also verify an into_nominal edge pointing at `w` does not block `succ_at` replay.
            ds(&mut st_nom).insert_edge(e_nom, w);
            assert!(!super::super::dl_rules::has_eligible_ordinary_edge(
                &ix, dx, &st_nom, w
            ));
            assert!(super::super::dl_rules::pred_c(
                &ix,
                z,
                &mut st_nom,
                w,
                cid_nom,
                &mut out_nom
            ));
            assert_eq!(run_nom.work(), 0);
            let mut g_nom = Guard::new(&mut out_nom);
            let mut f_nom = Found::default();
            succ_at(&ix, z, &mut st_nom, e1, ua, &mut f_nom, &mut g_nom);
            drain_admitted(&ix, &mut st_nom, f_nom, &mut g_nom);
            drop(g_nom);
            assert_eq!(
                run_nom.work(),
                1,
                "first real rooted edge after an into_nominal edge must replay cached clause"
            );

            // 8. `late("edge")` cache-before-edge replay in mode 2, plus second ordinary edge
            //    and rooted -> ordinary transition suppression via `pred_pending`.
            let mut st_late = State {
                init: true,
                ..State::default()
            };
            let run_late = DlRun::new(false, Default::default()).with_shared_facts(true);
            let mut out_late = Probe {
                run: &run_late,
                sent: Vec::new(),
                mine: Vec::new(),
            };
            let lb_l = atom(&ix, &out_late, b, ub);
            let la_l = atom(&ix, &out_late, a, ua);
            let cid_l = run_late.table.push(Clause::new(Vec::new(), vec![lb_l]));
            let cid_lm = run_late.table.push(Clause::new(vec![la_l], vec![la_l]));
            assert!(super::super::dl_rules::pred_c(
                &ix,
                z,
                &mut st_late,
                w,
                cid_l,
                &mut out_late
            ));
            assert!(super::super::dl_rules::pred_c(
                &ix,
                z,
                &mut st_late,
                w,
                cid_lm,
                &mut out_late
            ));
            assert_eq!(run_late.work(), 0);
            // First eligible ordinary edge `(e1, w)` triggers `late("edge")`: emits ONCE, skips marker.
            ds(&mut st_late).insert_edge(e1, w);
            let mut gl1 = Guard::new(&mut out_late);
            let mut fl1 = Found::default();
            assert!(super::super::dl_rules::late(
                &ix,
                z,
                &mut st_late,
                e1,
                w,
                "edge",
                false,
                &mut fl1,
                &mut gl1
            ));
            drain_admitted(&ix, &mut st_late, fl1, &mut gl1);
            drop(gl1);
            assert_eq!(
                run_late.work(),
                1,
                "late(\"edge\") on first eligible ordinary edge emits once and skips marker"
            );
            // Second eligible ordinary edge `(e2, w)` triggers `late("edge")`: suppressed!
            ds(&mut st_late).insert_edge(e2, w);
            let mut gl2 = Guard::new(&mut out_late);
            let mut fl2 = Found::default();
            assert!(super::super::dl_rules::late(
                &ix,
                z,
                &mut st_late,
                e2,
                w,
                "edge",
                false,
                &mut fl2,
                &mut gl2
            ));
            drain_admitted(&ix, &mut st_late, fl2, &mut gl2);
            drop(gl2);
            assert_eq!(
                run_late.work(),
                1,
                "late(\"edge\") on second ordinary edge must not duplicate constants-only clause"
            );

            // 9. `late("unit")` cache-before-edge replay on EL successor `a = head(e1).succ`,
            //    followed by a second unit `e2` sharing the same EL successor `a` (suppressed!).
            let succ_a = ix.head(e1).succ;
            assert_eq!(succ_a, ix.head(e2).succ);
            let mut st_u = State {
                init: true,
                ..State::default()
            };
            let run_u = DlRun::new(false, Default::default()).with_shared_facts(true);
            let mut out_u = Probe {
                run: &run_u,
                sent: Vec::new(),
                mine: Vec::new(),
            };
            let lb_u = atom(&ix, &out_u, b, ub);
            let cid_u = run_u.table.push(Clause::new(Vec::new(), vec![lb_u]));
            assert!(super::super::dl_rules::pred_c(
                &ix, z, &mut st_u, succ_a, cid_u, &mut out_u
            ));
            assert_eq!(run_u.work(), 0);
            st_u.subs.insert(e1);
            let mut gu1 = Guard::new(&mut out_u);
            let mut fu1 = Found::default();
            assert!(super::super::dl_rules::late(
                &ix, z, &mut st_u, e1, succ_a, "unit", false, &mut fu1, &mut gu1
            ));
            drain_admitted(&ix, &mut st_u, fu1, &mut gu1);
            drop(gu1);
            assert_eq!(
                run_u.work(),
                1,
                "late(\"unit\") on first unit existential replays cached constants-only clause once"
            );
            st_u.subs.insert(e2);
            let mut gu2 = Guard::new(&mut out_u);
            let mut fu2 = Found::default();
            assert!(super::super::dl_rules::late(
                &ix, z, &mut st_u, e2, succ_a, "unit", false, &mut fu2, &mut gu2
            ));
            drain_admitted(&ix, &mut st_u, fu2, &mut gu2);
            drop(gu2);
            assert_eq!(
                run_u.work(),
                1,
                "late(\"unit\") on second unit existential to same successor must not duplicate"
            );

            // 10. Rooted -> ordinary transition: once rooted edge `(e1, ua)` to `w` already
            //     replayed the cached clause, a subsequent `late("edge")` to `w` must NOT duplicate!
            let mut st_ro = State {
                init: true,
                ..State::default()
            };
            let run_ro = DlRun::new(false, Default::default()).with_shared_facts(true);
            let mut out_ro = Probe {
                run: &run_ro,
                sent: Vec::new(),
                mine: Vec::new(),
            };
            let lb_ro = atom(&ix, &out_ro, b, ub);
            let cid_ro = run_ro.table.push(Clause::new(Vec::new(), vec![lb_ro]));
            assert!(super::super::dl_rules::pred_c(
                &ix,
                z,
                &mut st_ro,
                w,
                cid_ro,
                &mut out_ro
            ));
            assert_eq!(run_ro.work(), 0);
            let mut gro1 = Guard::new(&mut out_ro);
            let mut fro1 = Found::default();
            succ_at(&ix, z, &mut st_ro, e1, ua, &mut fro1, &mut gro1);
            drain_admitted(&ix, &mut st_ro, fro1, &mut gro1);
            drop(gro1);
            assert_eq!(run_ro.work(), 1, "first rooted edge replays once");
            ds(&mut st_ro).insert_edge(e1, w);
            let mut gro2 = Guard::new(&mut out_ro);
            let mut fro2 = Found::default();
            assert!(super::super::dl_rules::late(
                &ix, z, &mut st_ro, e1, w, "edge", false, &mut fro2, &mut gro2
            ));
            drain_admitted(&ix, &mut st_ro, fro2, &mut gro2);
            drop(gro2);
            assert_eq!(
                run_ro.work(),
                1,
                "ordinary edge via late(\"edge\") after rooted edge must not re-emit constants-only clause"
            );
        });
    }

    #[test]
    fn g6_private_marker_and_existential_unit_with_dl_steps_off_and_repair_on() {
        // Astra §1 + Sol r1 P1 + Neon r1 Note 2 gate witness:
        // - Non-Horn (`Z2 ⊑ W1 ⊑ W2 ⊑ U1 ∨ U2`, `U1, U2 ⊑ ∃p.V`) so classification genuinely
        //   enters rooted Tier D (`Tier::Disjunctive`, `dl_work > 0`).
        // - Early predecessor `:Z` (via EL `Z ⊑ ∃p.V` -> `st.back`) and late predecessor `:Z2`
        //   (via multi-hop DL disjunction -> `x.dpreds`/`dedge`) both hold private conditional
        //   ground fact `G(c)` and neither mentions `:b`.
        // - Child `:V` reaches `:b`, receives root unit `E(b) = (∃r.A)(b)` via `RPred`, and
        //   must still deliver it (live + late replay) to `:Z` and `:Z2`, by `PredC` with
        //   forwarding off and as the root's own `RPred` with item 1061's forwarding on.
        // - Successor of `E = ∃r.A` requires BOTH `A(x)` and `s(y, x)` (via `r ⊑ s`) to derive
        //   `:Step1`, which feeds `:Hit` through anonymous successor `:M` combining with private
        //   `G(c)` (keeping the root free of any empty-body fact linking `b` and `c`), returning
        //   `A(x) ∧ s(y, x) ∧ G(c) → BHit(y)` to `:Z` / `:Z2`, which resolves `BHit(b) → L(c)`
        //   and entails `:Z ⊑ :Ans` and `:Z2 ⊑ :Ans`.
        use crate::ofn_read;
        let build_ofn = |with_r_sub_s: bool| {
            let sub_prop = if with_r_sub_s {
                "  SubObjectPropertyOf(:r :s)\n"
            } else {
                ""
            };
            format!(
                r#"Prefix(:=<http://example.org/g6#>)
Prefix(owl:=<http://www.w3.org/2002/07/owl#>)
Ontology(<http://example.org/g6>
  SubClassOf(:Z ObjectSomeValuesFrom(:q ObjectIntersectionOf(ObjectOneOf(:c) :G)))
  SubClassOf(:Z ObjectSomeValuesFrom(:p :V))
  SubClassOf(:Z2 ObjectSomeValuesFrom(:q ObjectIntersectionOf(ObjectOneOf(:c) :G)))
  SubClassOf(:Z2 ObjectSomeValuesFrom(:d1 :L1))
  SubClassOf(:L1 ObjectUnionOf(:L1a :L1b))
  SubClassOf(:L1a ObjectSomeValuesFrom(:d2 :L2))
  SubClassOf(:L1b ObjectSomeValuesFrom(:d2 :L2))
  SubClassOf(:L2 ObjectUnionOf(:L2a :L2b))
  SubClassOf(:L2a :L2Done)
  SubClassOf(:L2b :L2Done)
  SubClassOf(ObjectSomeValuesFrom(:d2 :L2Done) :L1Done)
  SubClassOf(ObjectSomeValuesFrom(:d1 :L1Done) :W3)
  SubClassOf(:W3 ObjectSomeValuesFrom(:p :V))
  SubClassOf(:V ObjectUnionOf(ObjectSomeValuesFrom(:k ObjectOneOf(:b)) :NoB))
  ClassAssertion(ObjectSomeValuesFrom(:r :A) :b)
{sub_prop}  SubClassOf(ObjectIntersectionOf(:A ObjectSomeValuesFrom(ObjectInverseOf(:s) owl:Thing)) :Step1)
  SubClassOf(:Step1 ObjectSomeValuesFrom(:m :M))
  SubClassOf(:M ObjectSomeValuesFrom(:n ObjectOneOf(:c)))
  SubClassOf(ObjectSomeValuesFrom(:n :G) :HitM)
  SubClassOf(ObjectSomeValuesFrom(:m :HitM) :Hit)
  SubClassOf(:Hit ObjectOneOf(:c))
  SubClassOf(ObjectSomeValuesFrom(:q :A) :Ans)
)
"#
            )
        };
        let ax = ofn_read::parse(&build_ofn(true)).unwrap().axioms;
        let cls = |n: &str| crate::model::Class::new(format!("http://example.org/g6#{n}"));
        let z = cls("Z");
        let z2 = cls("Z2");
        let ans = cls("Ans");
        let named = [
            "Z", "Z2", "L1", "L1a", "L1b", "L2", "L2a", "L2b", "L2Done", "L1Done", "W3", "V",
            "NoB", "A", "Step1", "M", "G", "HitM", "Hit", "Ans",
        ];
        // Exact non-trivial OWL 2 DL (HermiT) subsumptions among the 22 named classes:
        // - Z ⊑ Ans, Z2 ⊑ Ans (via private G(c) + b ∈ ∃r.A + r ⊑ s -> Step1 -> M -> HitM -> Hit ⊑ {c} -> A(c))
        // - L2a ⊑ L2Done, L2b ⊑ L2Done, L2 ⊑ L2Done (since L2 ⊑ L2a ⊔ L2b)
        // - L1a ⊑ L1Done, L1b ⊑ L1Done, L1 ⊑ L1Done (since L1a,L1b ⊑ ∃d2.L2 ⊑ ∃d2.L2Done ⊑ L1Done)
        // - Z2 ⊑ W3 (since Z2 ⊑ ∃d1.L1 ⊑ ∃d1.L1Done ⊑ W3)
        let expected_pairs: std::collections::BTreeSet<(&str, &str)> = [
            ("Z", "Ans"),
            ("Z2", "Ans"),
            ("Z2", "W3"),
            ("L1", "L1Done"),
            ("L1a", "L1Done"),
            ("L1b", "L1Done"),
            ("L2", "L2Done"),
            ("L2a", "L2Done"),
            ("L2b", "L2Done"),
        ]
        .into_iter()
        .collect();

        for (threads, expansion, dl_steps, repair) in [
            (1, super::super::Expansion::Cautious, true, false),
            (4, super::super::Expansion::Cautious, false, false),
            (1, super::super::Expansion::Eager, true, false),
            (1, super::super::Expansion::Cautious, true, true),
            (4, super::super::Expansion::Eager, false, true),
        ] {
            let limits = super::super::Limits {
                threads,
                expansion,
                rooted: true,
                rooted_decline: false,
                dl_steps,
                rooted_marker_repair: repair,
                ..super::super::Limits::default()
            };
            let (off, off_excl) = with_marker_diag_override(repair, || {
                super::super::dl_rules::with_shared_facts_override(false, || {
                    let mut k = super::super::Classifier::of(&ax);
                    (k.classify(&limits).unwrap(), k.excluded().len())
                })
            });
            // sharing on with forwarding explicitly off and on, so that the forwarding arm
            // differs from its control in forwarding alone
            let shared = |forward: bool| {
                with_marker_diag_override(repair, || {
                    super::super::dl_rules::with_shared_facts_override(true, || {
                        super::super::dl_rules::with_forward_facts_override(forward, || {
                            let mut k = super::super::Classifier::of(&ax);
                            (k.classify(&limits).unwrap(), k.excluded().len())
                        })
                    })
                })
            };
            let (nofwd, nofwd_excl) = shared(false);
            let (on, on_excl) = shared(true);
            let cfg =
                format!("threads={threads}, exp={expansion:?}, steps={dl_steps}, repair={repair}");
            for (arm, res, excl) in [
                ("OFF", &off, off_excl),
                ("ON forward=false", &nofwd, nofwd_excl),
                ("ON forward=true", &on, on_excl),
            ] {
                assert_eq!(
                    res.stats.tier,
                    super::super::Tier::Disjunctive,
                    "{cfg}: {arm} tier"
                );
                assert!(res.stats.dl_work > 0, "{cfg}: {arm} must do Tier D work");
                assert!(res.complete, "{cfg}: {arm} must complete");
                assert_eq!(excl, 0, "{cfg}: {arm} exclusions");
                assert!(
                    !res.stats.dl_over_budget
                        && !res.stats.dl_rooted_over
                        && !res.stats.dl_rooted_declined,
                    "{cfg}: {arm} no budget/decline fallback permitted"
                );
                assert_eq!(off.consistency, res.consistency, "{cfg}: {arm}");
                // Full named-class taxonomy equality against the exact OWL/HermiT set.
                let mut got = std::collections::BTreeSet::new();
                for &a_name in &named {
                    let ca = cls(a_name);
                    for &b_name in &named {
                        if a_name != b_name && res.taxonomy.is_subclass(&ca, &cls(b_name)) {
                            got.insert((a_name, b_name));
                        }
                    }
                }
                assert_eq!(
                    got, expected_pairs,
                    "{cfg}: {arm} taxonomy must match HermiT/OWL"
                );
                if repair && arm != "OFF" {
                    assert_eq!(
                        res.stats.dl_marker_deficits,
                        [0, 0, 0],
                        "{cfg}: {arm} real marker deficits must be zero with marker_diag enabled"
                    );
                }
            }
        }

        // Shared completion, exclusions, work and no-fallback invariants applied to every
        // negative control as well as the positive arms (Sol r2 P2).
        let assert_complete_control =
            |res: &super::super::Classification, excl: usize, label: &str| {
                assert_eq!(
                    res.stats.tier,
                    super::super::Tier::Disjunctive,
                    "{label}: tier"
                );
                assert!(res.stats.dl_work > 0, "{label}: must do Tier D work");
                assert!(res.complete, "{label}: must complete");
                assert_eq!(excl, 0, "{label}: must have 0 exclusions");
                assert!(
                    !res.stats.dl_over_budget
                        && !res.stats.dl_rooted_over
                        && !res.stats.dl_rooted_declined,
                    "{label}: no budget/decline fallback permitted"
                );
                // Unrelated non-Horn taxonomy edges must survive intact, proving the run
                // saturated normally rather than stopping early.
                for &(sub_n, sup_n) in &[
                    ("L1", "L1Done"),
                    ("L1a", "L1Done"),
                    ("L1b", "L1Done"),
                    ("L2", "L2Done"),
                    ("L2a", "L2Done"),
                    ("L2b", "L2Done"),
                    ("Z2", "W3"),
                ] {
                    assert!(
                        res.taxonomy.is_subclass(&cls(sub_n), &cls(sup_n)),
                        "{label}: unrelated subsumption {sub_n} ⊑ {sup_n} must survive"
                    );
                }
            };

        // Control 1 (unguarded D2): omitting the live + late non-root unit delivery (`PredC`,
        // or the forwarded `RPred`) with repair=false MUST break both `:Z ⊑ :Ans` and
        // `:Z2 ⊑ :Ans`, proving the fixture genuinely depends on G6's delivery to non-root
        // predecessors rather than a root shortcut.
        let ctrl_limits = super::super::Limits {
            threads: 1,
            expansion: super::super::Expansion::Cautious,
            rooted: true,
            rooted_decline: false,
            dl_steps: true,
            rooted_marker_repair: false,
            ..super::super::Limits::default()
        };
        let (ctrl_no_predc, ctrl_no_predc_excl) =
            super::super::dl_rules::with_shared_facts_override(true, || {
                super::super::dl_rules::with_g6_skip_predc_override(3, || {
                    let mut k = super::super::Classifier::of(&ax);
                    (k.classify(&ctrl_limits).unwrap(), k.excluded().len())
                })
            });
        assert_complete_control(&ctrl_no_predc, ctrl_no_predc_excl, "control 1");
        assert!(
            !ctrl_no_predc.taxonomy.is_subclass(&z, &ans),
            "control 1: omitting the non-root unit delivery must break Z ⊑ Ans"
        );
        assert!(
            !ctrl_no_predc.taxonomy.is_subclass(&z2, &ans),
            "control 1: omitting the non-root unit delivery must break Z2 ⊑ Ans"
        );

        // Control 2 (late replay): omitting ONLY late non-root unit replay (`dedge`/`back`)
        // MUST break late predecessor `:Z2 ⊑ :Ans`, proving late replay is genuinely exercised.
        let (ctrl_no_late, ctrl_no_late_excl) =
            super::super::dl_rules::with_shared_facts_override(true, || {
                super::super::dl_rules::with_g6_skip_predc_override(2, || {
                    let mut k = super::super::Classifier::of(&ax);
                    (k.classify(&ctrl_limits).unwrap(), k.excluded().len())
                })
            });
        assert_complete_control(&ctrl_no_late, ctrl_no_late_excl, "control 2");
        assert!(
            ctrl_no_late.taxonomy.is_subclass(&z, &ans),
            "control 2: early predecessor Z ⊑ Ans must still succeed via the live delivery"
        );
        assert!(
            !ctrl_no_late.taxonomy.is_subclass(&z2, &ans),
            "control 2: omitting late non-root unit replay must break late predecessor Z2 ⊑ Ans"
        );

        // Control 3 (`:Step1` / `r ⊑ s` necessity): removing `SubObjectPropertyOf(:r :s)`
        // MUST break `:Z ⊑ :Ans` and `:Z2 ⊑ :Ans`, proving `A(x) ∧ s(y, x) ∧ G(c)` is jointly needed.
        let ax_no_sub = ofn_read::parse(&build_ofn(false)).unwrap().axioms;
        let (ctrl_no_sub, ctrl_no_sub_excl) =
            super::super::dl_rules::with_shared_facts_override(true, || {
                let mut k = super::super::Classifier::of(&ax_no_sub);
                (k.classify(&ctrl_limits).unwrap(), k.excluded().len())
            });
        assert_complete_control(&ctrl_no_sub, ctrl_no_sub_excl, "control 3");
        assert!(
            !ctrl_no_sub.taxonomy.is_subclass(&z, &ans)
                && !ctrl_no_sub.taxonomy.is_subclass(&z2, &ans),
            "control 3: removing r ⊑ s must break Z ⊑ Ans and Z2 ⊑ Ans"
        );

        // Rule-level sender -> destination probe (Sol r2 P2). A root state takes `-> E(b)`
        // and derives the witnesses `r(b, f_E(b))` and `A(f_E(b))` itself, and every message
        // between the root, the sender `V` and the destinations is one that a rule emitted.
        // `Z` takes `-> E(b)` by `V`'s live delivery over `st_v.back` during `V`'s flush, and
        // `Z2` by the late replay of `dedge` after `V` processed it. Forwarding off is the
        // Pred control, in which each destination derives the witnesses locally. With
        // forwarding on, `V` forwards `-> E(b)` under the root's id, and each destination
        // leaves out the local witnesses, registers with the root for b, takes the
        // witnesses from the root and derives the return. This holds when the root saturates
        // before the contexts register and when they register after the root sent
        // `-> E(b)` and before it processes the witnesses.
        {
            let mut s = Sig::new();
            let nb = s.ind("b");
            let nc = s.ind("c");
            let [a, g, bhit, v_c, z_c, z2_c] =
                ["A", "G", "BHit", "V", "Z", "Z2"].map(|n| s.class(n));
            let p_role = s.role("p");
            let r = s.role("r");
            let s_role = s.role("s");
            s.ax.role_subs.push((r, s_role));
            let e_p = s.some_h(p_role, v_c);
            let e = s.positive_some_h(r, a);
            let (ix, _) = probe_ix(s);
            let dx = dix(&ix);
            let root = dx.root.expect("rooted index");
            let w = dx.hyp[&e];
            let RTerm::C(ub) = c(nb, &ix) else {
                unreachable!()
            };
            let RTerm::C(uc) = c(nc, &ix) else {
                unreachable!()
            };
            fn rpreds(sent: &[(Ex, Concl)], to: Ex) -> Vec<u32> {
                sent.iter()
                    .filter_map(|&(t, m)| match m {
                        Concl::RPred(cid) if t == to => Some(cid),
                        _ => None,
                    })
                    .collect()
            }
            for (forward, root_first) in [(false, true), (true, true), (true, false)] {
                let cfg = format!("forward={forward} root_first={root_first}");
                let run = DlRun::new(false, Default::default())
                    .with_shared_facts(true)
                    .with_forward_facts(forward);
                let mut out = Probe {
                    run: &run,
                    sent: Vec::new(),
                    mine: Vec::new(),
                };
                let le = atom(&ix, &out, e, ub);
                let lg = atom(&ix, &out, g, uc);
                let lbhit = atom(&ix, &out, bhit, ub);
                let inv = inv_of(&ix, dix(&ix));
                let lit_of = |v: XLit| match run.lits.lit(v, inv) {
                    Made::Lit(l) => l,
                    _ => panic!("literal"),
                };
                let laf = lit_of(XLit::Atom(a, RTerm::Fc(e, ub)));
                let lrf = lit_of(XLit::Role(r, RTerm::C(ub), RTerm::Fc(e, ub)));
                let ret_clause =
                    Clause::new(vec![Lit::x(a), Lit::ry(s_role), lg], vec![Lit::y(bhit)]);
                let cid_ret = run.table.push(ret_clause);
                let is_witness = |cid: u32| {
                    let h = run.table.get(cid).head();
                    h == [laf] || h == [lrf]
                };
                // the live unit `-> l` of a context, with its root provenance
                let unit = |st: &State, l: Lit| {
                    dl(st).and_then(|x| {
                        x.store
                            .live_clauses()
                            .find(|cl| cl.c.body().is_empty() && cl.c.head() == [l])
                            .map(|cl| cl.fact)
                    })
                };
                let root_fix =
                    |st: &mut State, out: &mut Probe| while flush(&ix, st, out, 64) > 0 {};

                // The root takes `-> E(b)` as its own conclusion, as from an assertion.
                let mut st_root = State::default();
                init(&ix, &mut st_root, &mut out);
                derive(&ix, &mut st_root, (Vec::new(), vec![le]), &mut out);
                out.sent.clear();
                let to_v = if root_first {
                    root_fix(&mut st_root, &mut out);
                    assert!(
                        unit(&st_root, laf).is_some() && unit(&st_root, lrf).is_some(),
                        "{cfg}: the root derives both witnesses"
                    );
                    out.sent.clear();
                    assert!(redge(&mut st_root, v_c, ub, &mut out));
                    let to_v = rpreds(&out.sent, v_c);
                    assert!(
                        to_v.iter().any(|&cid| is_witness(cid)),
                        "{cfg}: the saturated root replays the witnesses to V"
                    );
                    to_v
                } else {
                    // V registers first, and the root runs until it sends `-> E(b)`
                    assert!(redge(&mut st_root, v_c, ub, &mut out));
                    let mut steps = 0;
                    while !rpreds(&out.sent, v_c)
                        .iter()
                        .any(|&cid| run.table.get(cid).head() == [le])
                    {
                        assert!(
                            flush(&ix, &mut st_root, &mut out, 1) > 0 && steps < 10_000,
                            "{cfg}: the root sends -> E(b) to V"
                        );
                        steps += 1;
                    }
                    let to_v = rpreds(&out.sent, v_c);
                    assert!(
                        !to_v.iter().any(|&cid| is_witness(cid)),
                        "{cfg}: the root has not offered the witnesses yet"
                    );
                    to_v
                };
                let cid_eb = to_v
                    .iter()
                    .copied()
                    .find(|&cid| run.table.get(cid).head() == [le])
                    .expect("the root sends -> E(b) to V");

                // Sender `V`: has `root` in `dpreds` (must be skipped by D2) and early
                // predecessor `Z` pre-registered in `st_v.back` over `p` BEFORE `V` processes
                // `-> E(b)`.
                let mut st_v = State {
                    init: true,
                    ..State::default()
                };
                let mut back_z = super::super::saturate::Small::default();
                back_z.insert(z_c);
                st_v.back.push((p_role, back_z));
                assert!(super::super::dl_rules::dedge(
                    &ix, v_c, &mut st_v, root, e_p, &mut out
                ));
                out.sent.clear();
                // V takes the root's messages, among them `-> E(b)` with `Stored::fact == true`.
                for cid in to_v {
                    rpred_c(&ix, &mut st_v, cid, &mut out);
                }
                assert_eq!(
                    unit(&st_v, le),
                    Some(true),
                    "{cfg}: sender V must store -> E(b) with Stored::fact == true"
                );
                super::super::dl_rules::flush(&ix, v_c, &mut st_v, &mut out, 64);
                let from_v = |out: &Probe, to: Ex| {
                    out.sent.iter().find_map(|&(t, msg)| match msg {
                        Concl::PredC(from, cid)
                            if !forward
                                && t == to
                                && from == v_c
                                && run.table.get(cid).body().is_empty()
                                && run.table.get(cid).head() == [le] =>
                        {
                            Some(cid)
                        }
                        Concl::RPred(cid) if forward && t == to && cid == cid_eb => Some(cid),
                        _ => None,
                    })
                };
                let cid_early =
                    from_v(&out, z_c).expect("early Z must receive -> E(b) from V when V flushes");
                assert!(
                    !out.sent.iter().any(|&(to, msg)| to == z_c
                        && forward
                        && matches!(msg, Concl::PredC(from, _) if from == v_c)),
                    "{cfg}: forwarding sends the root unit as the root's delivery, not Pred"
                );
                assert!(
                    !out.sent.iter().any(|&(to, msg)| {
                        to == root
                            && (matches!(msg, Concl::PredC(from, _) if from == v_c)
                                || matches!(msg, Concl::RPred(_)))
                    }),
                    "{cfg}: D2 must still skip the live unit back to root"
                );
                assert!(
                    !out.sent.iter().any(|&(to, _)| to == z2_c),
                    "{cfg}: unregistered late Z2 must not receive -> E(b) before dedge"
                );

                // Late predecessor `Z2` registers with `V` AFTER `V` already processed `-> E(b)`.
                out.sent.clear();
                assert!(super::super::dl_rules::dedge(
                    &ix, v_c, &mut st_v, z2_c, e_p, &mut out
                ));
                let cid_late =
                    from_v(&out, z2_c).expect("late Z2 must receive -> E(b) replayed via dedge");

                // Each destination holds private `-> G(c)` and takes `-> E(b)` from `V`.
                let mut dests = Vec::new();
                for (label, dest, cid_delivered, use_unit_edge) in [
                    ("early Z (live delivery)", z_c, cid_early, true),
                    ("late Z2 (dedge replay)", z2_c, cid_late, false),
                ] {
                    let mut st = State {
                        init: true,
                        ..State::default()
                    };
                    if use_unit_edge {
                        st.subs.insert(e_p);
                    } else {
                        ds(&mut st).insert_edge(e_p, v_c);
                    }
                    super::super::dl_rules::derive(&ix, &mut st, (Vec::new(), vec![lg]), &mut out);
                    out.sent.clear();
                    let mut msgs = Vec::new();
                    // the destination's messages before the root's delivery
                    let mut pre = Vec::new();
                    if forward {
                        assert!(rpred_c(&ix, &mut st, cid_delivered, &mut out));
                        super::super::dl_rules::flush(&ix, dest, &mut st, &mut out, 64);
                        assert!(
                            unit(&st, laf).is_none() && unit(&st, lrf).is_none(),
                            "{cfg} {label}: the destination leaves out the local witnesses"
                        );
                        // the destination's registrations reach the root
                        let regs: Vec<u32> = out
                            .sent
                            .iter()
                            .filter_map(|&(to, c)| match c {
                                Concl::REdge(from, u) if to == root && from == dest => Some(u),
                                _ => None,
                            })
                            .collect();
                        assert!(
                            regs.contains(&ub),
                            "{cfg} {label}: destination must register with the root for b"
                        );
                        out.sent.clear();
                        for u in regs {
                            redge(&mut st_root, dest, u, &mut out);
                        }
                        msgs = rpreds(&out.sent, dest);
                    } else {
                        assert!(super::super::dl_rules::pred_c(
                            &ix,
                            dest,
                            &mut st,
                            v_c,
                            cid_delivered,
                            &mut out
                        ));
                        super::super::dl_rules::flush(&ix, dest, &mut st, &mut out, 64);
                        assert!(
                            unit(&st, laf) == Some(false) && unit(&st, lrf) == Some(false),
                            "{cfg} {label}: the Pred control derives the witnesses locally"
                        );
                        pre = std::mem::take(&mut out.sent);
                    }
                    dests.push((label, dest, st, msgs, pre));
                }
                if forward && !root_first {
                    // the root processes the witnesses only now and offers them to the
                    // contexts registered for b
                    for (label, _, _, msgs, _) in &dests {
                        assert!(
                            !msgs.iter().any(|&cid| is_witness(cid)),
                            "{cfg} {label}: no witness before the root processes it"
                        );
                    }
                    out.sent.clear();
                    root_fix(&mut st_root, &mut out);
                    for (_, dest, _, msgs, _) in &mut dests {
                        msgs.extend(rpreds(&out.sent, *dest));
                    }
                }

                for (label, dest, mut st, msgs, pre) in dests {
                    out.sent = pre;
                    out.mine.clear();
                    if forward {
                        assert!(
                            msgs.iter().filter(|&&cid| is_witness(cid)).count() == 2,
                            "{cfg} {label}: the root delivers both witnesses"
                        );
                        for cid in msgs {
                            let took = rpred_c(&ix, &mut st, cid, &mut out);
                            if cid == cid_eb {
                                assert!(!took, "{cfg} {label}: -> E(b) is taken once");
                            }
                        }
                        super::super::dl_rules::flush(&ix, dest, &mut st, &mut out, 64);
                        assert!(
                            unit(&st, laf) == Some(true) && unit(&st, lrf) == Some(true),
                            "{cfg} {label}: the witnesses are the root's units"
                        );
                    }

                    let r_st = dl(&st)
                        .and_then(|x| x.root.as_deref())
                        .expect("destination must have RootSt");
                    assert!(
                        r_st.succ_set.contains(&(e, ub)),
                        "{cfg} {label}: destination must open rooted existential edge (E, b)"
                    );
                    assert!(
                        out.sent.iter().any(|&(to, c)| to == w
                            && matches!(c, Concl::DEdge(from, f) if from == dest && f == e)),
                        "{cfg} {label}: destination must send DEdge(dest, E) to successor w"
                    );
                    assert!(
                        (r_st.ground_sent_early.contains(&(w, lg.xid()))
                            || r_st
                                .ground_positions
                                .get(&lg.xid())
                                .is_some_and(|&p| { (p as usize) < r_st.next_ground_send(w) }))
                            && out.sent.iter().any(|&(to, c)| {
                                to == w && matches!(c, Concl::HypL(xid) if xid == lg.xid())
                            }),
                        "{cfg} {label}: destination must forward private ground marker G(c) to successor w"
                    );

                    // Successor `w` returns `A(x) ∧ s(y, x) ∧ G(c) -> BHit(y)` to destination.
                    assert!(super::super::dl_rules::pred_c(
                        &ix, dest, &mut st, w, cid_ret, &mut out
                    ));
                    super::super::dl_rules::flush(&ix, dest, &mut st, &mut out, 64);
                    assert!(
                        unit(&st, lbhit).is_some(),
                        "{cfg} {label}: destination must derive -> BHit(b) from w's return and private G(c)"
                    );
                }
            }
        }
    }

    #[test]
    fn constants_only_replays_on_first_rooted_edge_in_late_unit_mode_0() {
        // Sol r1 P2 + Sol r2 P2:
        // - Order A (mode 0): cache -> eligible ordinary edge -> first rooted edge -> second
        //   rooted edge must replay cached constants-only clauses (both `-> B(b)` and empty
        //   `[] -> []`) once and not duplicate on a second rooted edge.
        // - Order B (inverse, mode 0 AND mode 1): eligible ordinary edge -> `pred_c` (emits
        //   immediately) -> first rooted edge must NOT emit `-> B(b)` or `[] -> []` a second
        //   time when sharing is ON.
        // - Order C (mixed, mode 0): `cid1` cached before ordinary edge -> ordinary edge ->
        //   `cid2` arrives via `pred_c` (emitted immediately) -> first rooted edge replays ONLY
        //   `cid1` and does NOT re-emit `cid2`.
        let mut s = Sig::new();
        let na = s.ind("a");
        let nb = s.ind("b");
        let [a, b, z] = ["A", "B", "Z"].map(|n| s.class(n));
        let r = s.role("r");
        let e1 = s.some_h(r, a);
        let (ix, _) = probe_ix(s);
        let dx = dix(&ix);
        let w = dx.hyp[&e1];
        let RTerm::C(ua) = c(na, &ix) else {
            unreachable!()
        };
        let RTerm::C(ub) = c(nb, &ix) else {
            unreachable!()
        };

        super::super::dl_rules::with_late_unit_mode_override(0, || {
            for share in [false, true] {
                let run = DlRun::new(false, Default::default()).with_shared_facts(share);
                let mut out = Probe {
                    run: &run,
                    sent: Vec::new(),
                    mine: Vec::new(),
                };
                let mut st = State {
                    init: true,
                    ..State::default()
                };
                let lb = atom(&ix, &out, b, ub);
                let cid_unit = run.table.push(Clause::new(Vec::new(), vec![lb]));
                // Order A (unit): 1. Cache before any edge: 0 derivations.
                assert!(super::super::dl_rules::pred_c(
                    &ix, z, &mut st, w, cid_unit, &mut out
                ));
                assert_eq!(run.work(), 0, "share={share}: cached before edge");

                // 2. Open an eligible ordinary edge in late_unit_mode 0: late() does NOT replay.
                ds(&mut st).insert_edge(e1, w);
                let mut gl = Guard::new(&mut out);
                let mut f_late = Found::default();
                let replayed = super::super::dl_rules::late(
                    &ix,
                    z,
                    &mut st,
                    e1,
                    w,
                    "edge",
                    false,
                    &mut f_late,
                    &mut gl,
                );
                assert!(!replayed, "share={share}: mode 0 does not replay");
                drain_admitted(&ix, &mut st, f_late, &mut gl);
                drop(gl);
                assert_eq!(run.work(), 0, "share={share}: mode 0 ordinary edge emits 0");

                // 3. First rooted edge `(e1, ua)` to `w`: must emit `-> B(b)`!
                let mut g1 = Guard::new(&mut out);
                let mut f1 = Found::default();
                succ_at(&ix, z, &mut st, e1, ua, &mut f1, &mut g1);
                drain_admitted(&ix, &mut st, f1, &mut g1);
                drop(g1);
                assert_eq!(
                    run.work(),
                    1,
                    "share={share}: first rooted edge in mode 0 must emit cached constants-only unit"
                );

                // 4. Second rooted edge `(e1, ub)` to `w`: must NOT duplicate when sharing is ON.
                let mut g2 = Guard::new(&mut out);
                let mut f2 = Found::default();
                succ_at(&ix, z, &mut st, e1, ub, &mut f2, &mut g2);
                drain_admitted(&ix, &mut st, f2, &mut g2);
                drop(g2);
                if share {
                    assert_eq!(
                        run.work(),
                        1,
                        "share=true: second rooted edge must not re-emit constants-only unit"
                    );
                }

                // Order A (empty clause `[] -> []`, delivers BOTTOM).
                let mut st_e = State {
                    init: true,
                    ..State::default()
                };
                let run_e = DlRun::new(false, Default::default()).with_shared_facts(share);
                let mut out_e = Probe {
                    run: &run_e,
                    sent: Vec::new(),
                    mine: Vec::new(),
                };
                let cid_empty = run_e.empty();
                assert!(super::super::dl_rules::pred_c(
                    &ix, z, &mut st_e, w, cid_empty, &mut out_e
                ));
                assert!(!out_e.mine.contains(&Concl::Sub(BOTTOM)));
                ds(&mut st_e).insert_edge(e1, w);
                let mut gel = Guard::new(&mut out_e);
                let mut fe_late = Found::default();
                assert!(!super::super::dl_rules::late(
                    &ix,
                    z,
                    &mut st_e,
                    e1,
                    w,
                    "edge",
                    false,
                    &mut fe_late,
                    &mut gel
                ));
                drain_admitted(&ix, &mut st_e, fe_late, &mut gel);
                drop(gel);
                assert!(!out_e.mine.contains(&Concl::Sub(BOTTOM)));
                let mut ge1 = Guard::new(&mut out_e);
                let mut fe1 = Found::default();
                succ_at(&ix, z, &mut st_e, e1, ua, &mut fe1, &mut ge1);
                drain_admitted(&ix, &mut st_e, fe1, &mut ge1);
                drop(ge1);
                assert!(
                    out_e.mine.contains(&Concl::Sub(BOTTOM)),
                    "share={share}: first rooted edge in mode 0 must deliver cached empty clause"
                );
            }

            // Order C (mixed in mode 0, sharing ON): `cid1` cached before ordinary edge,
            // ordinary edge opens (no replay), `cid2` arrives via `pred_c` (emits immediately),
            // then first rooted edge replays ONLY `cid1` and does NOT re-emit `cid2`.
            let run_m = DlRun::new(false, Default::default()).with_shared_facts(true);
            let mut out_m = Probe {
                run: &run_m,
                sent: Vec::new(),
                mine: Vec::new(),
            };
            let mut st_m = State {
                init: true,
                ..State::default()
            };
            let la_m = atom(&ix, &out_m, a, ua);
            let lb_m = atom(&ix, &out_m, b, ub);
            let cid1 = run_m.table.push(Clause::new(Vec::new(), vec![lb_m]));
            let cid2 = run_m.table.push(Clause::new(Vec::new(), vec![la_m]));
            assert!(super::super::dl_rules::pred_c(
                &ix, z, &mut st_m, w, cid1, &mut out_m
            ));
            assert_eq!(run_m.work(), 0, "mixed mode 0: cid1 cached before edge");
            ds(&mut st_m).insert_edge(e1, w);
            let mut glm = Guard::new(&mut out_m);
            let mut flm = Found::default();
            assert!(!super::super::dl_rules::late(
                &ix, z, &mut st_m, e1, w, "edge", false, &mut flm, &mut glm
            ));
            drain_admitted(&ix, &mut st_m, flm, &mut glm);
            drop(glm);
            assert_eq!(run_m.work(), 0);
            assert!(super::super::dl_rules::pred_c(
                &ix, z, &mut st_m, w, cid2, &mut out_m
            ));
            assert_eq!(
                run_m.work(),
                1,
                "mixed mode 0: cid2 emitted immediately over existing ordinary edge"
            );
            let mut gm1 = Guard::new(&mut out_m);
            let mut fm1 = Found::default();
            succ_at(&ix, z, &mut st_m, e1, ua, &mut fm1, &mut gm1);
            drain_admitted(&ix, &mut st_m, fm1, &mut gm1);
            drop(gm1);
            assert_eq!(
                run_m.work(),
                2,
                "mixed mode 0: first rooted edge must emit only pending cid1, not re-emit cid2"
            );
        });

        // Order B (inverse arrival order: ordinary edge -> `pred_c` -> first rooted edge)
        // in BOTH mode 0 and mode 1, for both `-> B(b)` and empty clause `[] -> []`:
        // `pred_c` emits immediately, so the subsequent first rooted edge MUST NOT duplicate.
        for mode in [0u8, 1u8] {
            super::super::dl_rules::with_late_unit_mode_override(mode, || {
                // Unit clause `-> B(b)`
                let run_inv = DlRun::new(false, Default::default()).with_shared_facts(true);
                let mut out_inv = Probe {
                    run: &run_inv,
                    sent: Vec::new(),
                    mine: Vec::new(),
                };
                let mut st_inv = State {
                    init: true,
                    ..State::default()
                };
                let lb_inv = atom(&ix, &out_inv, b, ub);
                let cid_inv = run_inv.table.push(Clause::new(Vec::new(), vec![lb_inv]));
                ds(&mut st_inv).insert_edge(e1, w);
                assert!(super::super::dl_rules::pred_c(
                    &ix,
                    z,
                    &mut st_inv,
                    w,
                    cid_inv,
                    &mut out_inv
                ));
                assert_eq!(
                    run_inv.work(),
                    1,
                    "mode {mode} inverse unit: pred_c over ordinary edge emits once"
                );
                let mut gi = Guard::new(&mut out_inv);
                let mut fi = Found::default();
                succ_at(&ix, z, &mut st_inv, e1, ua, &mut fi, &mut gi);
                drain_admitted(&ix, &mut st_inv, fi, &mut gi);
                drop(gi);
                assert_eq!(
                    run_inv.work(),
                    1,
                    "mode {mode} inverse unit: first rooted edge must NOT replay already-emitted clause"
                );

                // Empty clause `[] -> []`
                let run_ie = DlRun::new(false, Default::default()).with_shared_facts(true);
                let mut out_ie = Probe {
                    run: &run_ie,
                    sent: Vec::new(),
                    mine: Vec::new(),
                };
                let mut st_ie = State {
                    init: true,
                    ..State::default()
                };
                let cid_ie = run_ie.empty();
                ds(&mut st_ie).insert_edge(e1, w);
                assert!(super::super::dl_rules::pred_c(
                    &ix,
                    z,
                    &mut st_ie,
                    w,
                    cid_ie,
                    &mut out_ie
                ));
                assert_eq!(
                    run_ie.work(),
                    1,
                    "mode {mode} inverse empty: pred_c over ordinary edge emits once"
                );
                assert!(
                    out_ie.mine.contains(&Concl::Sub(BOTTOM)),
                    "mode {mode} inverse empty: must deliver BOTTOM on pred_c"
                );
                let mut gie = Guard::new(&mut out_ie);
                let mut fie = Found::default();
                succ_at(&ix, z, &mut st_ie, e1, ua, &mut fie, &mut gie);
                drain_admitted(&ix, &mut st_ie, fie, &mut gie);
                drop(gie);
                assert_eq!(
                    run_ie.work(),
                    1,
                    "mode {mode} inverse empty: first rooted edge must NOT replay already-emitted empty clause"
                );
            });
        }
    }

    #[test]
    fn const_eq_rejects_disjunctive_conditional_inequality_and_function_terms() {
        let mut run = DlRun::new(false, Default::default());
        run.merge_skip = Some(99);
        let mk = |xl: XLit| match run.lits.lit(xl, |_| None) {
            Made::Lit(l) => l,
            other => panic!("expected literal for {xl:?}, got {other:?}"),
        };
        let eq_uv = mk(XLit::Eq(RTerm::C(1), RTerm::C(2)));
        let eq_skip = mk(XLit::Eq(RTerm::C(99), RTerm::C(2)));
        let ne_uv = mk(XLit::Ne(RTerm::C(1), RTerm::C(2)));
        let eq_fn = mk(XLit::Eq(RTerm::C(1), RTerm::Fc(7, 2)));
        let eq_var = mk(XLit::Eq(RTerm::X, RTerm::C(2)));
        let atom_c = mk(XLit::Atom(10, RTerm::C(1)));
        let probe = Probe {
            run: &run,
            sent: Vec::new(),
            mine: Vec::new(),
        };
        let inv = |_: Role| None;

        // Genuine unconditional unit constant equality -> accepted.
        assert_eq!(
            const_eq(&probe, &Clause::new(Vec::new(), vec![eq_uv]), inv, u32::MAX),
            Some((1, 2))
        );
        // Disjunctive equality -> rejected.
        assert_eq!(
            const_eq(
                &probe,
                &Clause::new(Vec::new(), vec![eq_uv, atom_c]),
                inv,
                u32::MAX
            ),
            None
        );
        // Conditional equality (non-empty body) -> rejected.
        assert_eq!(
            const_eq(
                &probe,
                &Clause::new(vec![atom_c], vec![eq_uv]),
                inv,
                u32::MAX
            ),
            None
        );
        // Inequality -> rejected.
        assert_eq!(
            const_eq(&probe, &Clause::new(Vec::new(), vec![ne_uv]), inv, u32::MAX),
            None
        );
        // Function term equality -> rejected.
        assert_eq!(
            const_eq(&probe, &Clause::new(Vec::new(), vec![eq_fn]), inv, u32::MAX),
            None
        );
        // Variable equality -> rejected.
        assert_eq!(
            const_eq(
                &probe,
                &Clause::new(Vec::new(), vec![eq_var]),
                inv,
                u32::MAX
            ),
            None
        );
        // Skipped constant -> rejected.
        assert_eq!(
            const_eq(
                &probe,
                &Clause::new(Vec::new(), vec![eq_skip]),
                inv,
                u32::MAX
            ),
            None
        );
    }

    #[test]
    fn sink_adapters_forward_halt_merge() {
        struct FlagSink {
            calls: std::cell::Cell<usize>,
            win: bool,
        }
        impl Sink for FlagSink {
            fn send(&mut self, _: Ex, _: Concl) {}
            fn me(&mut self, _: Concl) {}
            fn halt_merge(&self) -> bool {
                self.calls.set(self.calls.get() + 1);
                self.win
            }
        }
        let mut inner = FlagSink {
            calls: std::cell::Cell::new(0),
            win: true,
        };
        {
            let g = Guard::new(&mut inner);
            assert!(g.halt_merge());
        }
        assert_eq!(inner.calls.get(), 1);
        {
            let g = DlGuard::new(&mut inner);
            assert!(g.halt_merge());
        }
        assert_eq!(inner.calls.get(), 2);
        {
            let g = CreditGuard::new(&mut inner, 0);
            assert!(g.halt_merge());
        }
        assert_eq!(inner.calls.get(), 3);
        inner.win = false;
        {
            let mut g1 = Guard::new(&mut inner);
            let mut g2 = DlGuard::new(&mut g1);
            let g3 = CreditGuard::new(&mut g2, 0);
            assert!(!g3.halt_merge());
        }
        assert_eq!(inner.calls.get(), 4);
    }

    #[test]
    fn harvest_meters_reads_polls_and_transfers_single_debit() {
        struct HarvestSink<'a> {
            run: &'a DlRun,
            admit_ok: bool,
            halt_ok: bool,
            go_on_calls: std::cell::Cell<usize>,
            admitted_total: usize,
            committed_kept: usize,
            committed_released: usize,
        }
        impl Sink for HarvestSink<'_> {
            fn send(&mut self, _: Ex, _: Concl) {}
            fn me(&mut self, _: Concl) {}
            fn dl(&self) -> &DlRun {
                self.run
            }
            fn go_on(&self) -> bool {
                self.go_on_calls.set(self.go_on_calls.get() + 1);
                true
            }
            fn admit_dl(&mut self, bytes: usize) -> bool {
                if !self.admit_ok {
                    return false;
                }
                self.admitted_total += bytes;
                true
            }
            fn commit_dl(&mut self, admitted: usize, kept: usize) {
                self.committed_kept += kept;
                self.committed_released += admitted.saturating_sub(kept);
            }
            fn halt_merge(&self) -> bool {
                self.halt_ok
            }
        }

        let run = DlRun::new(false, Default::default());
        run.set_merge(true);
        let mk = |xl: XLit| match run.lits.lit(xl, |_| None) {
            Made::Lit(l) => l,
            other => panic!("expected literal for {xl:?}, got {other:?}"),
        };
        let eq01 = mk(XLit::Eq(RTerm::C(0), RTerm::C(1)));
        let eq23 = mk(XLit::Eq(RTerm::C(2), RTerm::C(3)));
        let atom = mk(XLit::Atom(5, RTerm::C(0)));
        let inv = |_: Role| None;

        let mut x = DlSt::default();
        // Add 1100 distinct non-eq clauses to exercise Scan metering past M_SCAN=1024,
        // plus two live unit equalities and one disjunctive equality.
        for i in 0..1100u32 {
            let body_lit = mk(XLit::Atom(100 + i, RTerm::C(0)));
            let _ = x.store.add(Clause::new(vec![body_lit], vec![eq01]));
        }
        // Mark half dead to confirm dead slots are metered too.
        for s in x.store.clauses.iter_mut().step_by(2) {
            s.set_dead_for_test(true);
        }
        let _ = x.store.add(Clause::new(Vec::new(), vec![eq01]));
        let _ = x.store.add(Clause::new(Vec::new(), vec![eq23]));
        let _ = x.store.add(Clause::new(Vec::new(), vec![eq01, atom]));

        // Case 1: admission refusal -> false, zero debit kept, no payload.
        let mut s_refuse = HarvestSink {
            run: &run,
            admit_ok: false,
            halt_ok: true,
            go_on_calls: std::cell::Cell::new(0),
            admitted_total: 0,
            committed_kept: 0,
            committed_released: 0,
        };
        assert!(!harvest_and_halt_merge(
            &mut x,
            inv,
            u32::MAX,
            &mut s_refuse
        ));
        assert_eq!(s_refuse.admitted_total, 0);
        assert_eq!(s_refuse.committed_kept, 0);
        assert!(run.take_merged().is_none());
        assert!(run.work() > 0, "Pass 1 must meter reads via Scan");

        // Case 2: lost stop race (`halt_merge` returns false) -> debit released, no payload.
        let mut s_race = HarvestSink {
            run: &run,
            admit_ok: true,
            halt_ok: false,
            go_on_calls: std::cell::Cell::new(0),
            admitted_total: 0,
            committed_kept: 0,
            committed_released: 0,
        };
        assert!(!harvest_and_halt_merge(&mut x, inv, u32::MAX, &mut s_race));
        let want_bytes = 2 * std::mem::size_of::<(u32, u32)>();
        assert_eq!(s_race.admitted_total, want_bytes);
        assert_eq!(s_race.committed_kept, 0);
        assert_eq!(s_race.committed_released, want_bytes);
        assert!(run.take_merged().is_none());

        // Case 3: winning publish -> exact single debit committed, exact 2 pairs, zero realloc.
        let mut s_win = HarvestSink {
            run: &run,
            admit_ok: true,
            halt_ok: true,
            go_on_calls: std::cell::Cell::new(0),
            admitted_total: 0,
            committed_kept: 0,
            committed_released: 0,
        };
        assert!(harvest_and_halt_merge(&mut x, inv, u32::MAX, &mut s_win));
        assert!(
            s_win.go_on_calls.get() >= 4,
            "both passes must poll via Scan plus once before publication"
        );
        assert_eq!(s_win.admitted_total, want_bytes);
        assert_eq!(s_win.committed_kept, want_bytes);
        assert_eq!(s_win.committed_released, 0);
        let (pairs, kept) = run.take_merged().expect("winning payload stored");
        assert_eq!(kept, want_bytes);
        assert_eq!(pairs.capacity(), 2);
        assert_eq!(pairs, vec![(0, 1), (2, 3)]);
    }

    #[test]
    fn disj_const_eq_eligibility_tiebreak_reversed_decided_provenance_and_rescan() {
        use super::super::dl_rules::{SplitCand, SplitMode};

        let mut run = DlRun::new(false, Default::default());
        // Rank map: c0 -> rank 1, c1 -> rank 0 (reversed order vs raw u32!),
        // c2 -> rank 2, c3 -> u32::MAX (ineligible: e.g. anonymous or active hub),
        // c4 -> rank 3 (simulates input `urn:sparkles:internal:hub` when not active hub).
        run.configure_split(
            SplitMode::ProbeOnly,
            16_384,
            1,
            vec![1, 0, 2, u32::MAX, 3].into_boxed_slice(),
            vec![(1, 2)].into_boxed_slice(), // epoch-local IDs (1, 2) are ALREADY decided !=
        );
        let mk = |xl: XLit| match run.lits.lit(xl, |_| None) {
            Made::Lit(l) => l,
            other => panic!("expected literal for {xl:?}, got {other:?}"),
        };
        let inv = |_: Role| None;

        // Reversed spelling `c0 ≈ c1` (ranks 1 and 0) normalizes to `(lo=0, hi=1)` (raw c1, c0).
        let eq01 = mk(XLit::Eq(RTerm::C(0), RTerm::C(1)));
        let eq12 = mk(XLit::Eq(RTerm::C(1), RTerm::C(2))); // already decided in branch_neq!
        let eq03 = mk(XLit::Eq(RTerm::C(0), RTerm::C(3))); // c3 ineligible (u32::MAX)!
        let eq24 = mk(XLit::Eq(RTerm::C(2), RTerm::C(4))); // c4 eligible (rank 3)
        let atom = mk(XLit::Atom(7, RTerm::C(0)));

        // 1. Unit clause (len < 2) or conditional clause (non-empty body) -> None.
        let mut scan = Scan(0);
        let polls = std::cell::Cell::new(0usize);
        let mut poll = |_: &mut usize| {
            polls.set(polls.get() + 1);
            true
        };
        assert_eq!(
            disj_const_eq(
                &Clause::new(Vec::new(), vec![eq01]),
                0,
                &run,
                inv,
                &mut scan,
                &mut poll
            ),
            None
        );
        assert_eq!(
            disj_const_eq(
                &Clause::new(vec![atom], vec![eq01, eq24]),
                1,
                &run,
                inv,
                &mut scan,
                &mut poll
            ),
            None
        );

        // 2. All-decided / ineligible disjuncts -> None.
        assert_eq!(
            disj_const_eq(
                &Clause::new(Vec::new(), vec![eq12, eq03]),
                2,
                &run,
                inv,
                &mut scan,
                &mut poll
            ),
            None
        );

        // 3. Pure equality disjunction skipping decided `eq12` -> prio 2, picks (rank 0, rank 1).
        let c_pure = Clause::new(Vec::new(), vec![eq12, eq24, eq01]);
        let got_pure =
            disj_const_eq(&c_pure, 10, &run, inv, &mut scan, &mut poll).expect("pure candidate");
        assert_eq!(
            got_pure,
            SplitCand {
                epoch: 1,
                prio: 2,
                head_len: 3,
                rank_lo: 0,
                rank_hi: 1,
                u_id: 1,
                v_id: 0,
                clause_id: 10,
            }
        );

        // 4. Mixed disjunction (with atom + eq24) -> prio 1 (strictly lower priority than pure).
        let c_mixed = Clause::new(Vec::new(), vec![atom, eq24]);
        let got_mixed =
            disj_const_eq(&c_mixed, 11, &run, inv, &mut scan, &mut poll).expect("mixed candidate");
        assert_eq!(got_mixed.prio, 1);
        assert_eq!((got_mixed.rank_lo, got_mixed.rank_hi), (2, 3));

        // 5. Tie-break: higher prio wins; atomic hints update monotonically.
        run.record_split_cand(got_mixed);
        assert!(
            run.has_split_cand
                .load(std::sync::atomic::Ordering::Acquire)
        );
        assert_eq!(
            run.best_split_prio
                .load(std::sync::atomic::Ordering::Acquire),
            1
        );
        run.record_split_cand(got_pure);
        assert_eq!(
            run.best_split_prio
                .load(std::sync::atomic::Ordering::Acquire),
            2
        );

        // 6. Long head (> HEAD_POLL_EVERY=1024) meters reads and polls cooperatively.
        let mut long_head = Vec::with_capacity(1100);
        for i in 0..1099u32 {
            long_head.push(mk(XLit::Atom(200 + i, RTerm::C(0))));
        }
        long_head.push(eq01);
        let c_long = Clause::new(Vec::new(), long_head);
        let polls_before = polls.get();
        let scan_before = scan.0;
        let got_long = disj_const_eq(&c_long, 20, &run, inv, &mut scan, &mut poll)
            .expect("long head candidate");
        assert_eq!(got_long.prio, 1);
        assert!(
            polls.get() > polls_before,
            "long head must poll every HEAD_POLL_EVERY"
        );
        assert!(
            scan.0 >= scan_before + 1100,
            "long head must meter every literal"
        );

        // 7. Full-width `u32` constant IDs around 2^31 (no i32 sign truncation).
        let big_u = (1u32 << 31) + 5;
        let big_v = (1u32 << 31) + 9;
        let eq_big = mk(XLit::Eq(RTerm::C(big_u), RTerm::C(big_v)));
        assert_eq!(
            disj_const_eq(
                &Clause::new(Vec::new(), vec![eq_big, atom]),
                21,
                &run,
                inv,
                &mut scan,
                &mut poll
            ),
            None
        );

        // 8. Stale-candidate rescan refreshes BOTH atomic hints (`has_split_cand` and
        //    `best_split_prio`) across a long store with dead slots.
        let mut sig = Sig::new();
        sig.ind("a");
        let (ix, _) = probe_ix(sig);
        let mut x = DlSt::default();
        let id_pure = x.store.clauses.len();
        let _ = x.store.add(c_pure);
        let id_mixed = x.store.clauses.len();
        let _ = x.store.add(c_mixed);
        for i in 0..1100u32 {
            let b = mk(XLit::Atom(5000 + i, RTerm::C(0)));
            let _ = x.store.add(Clause::new(vec![b], vec![atom]));
        }
        x.store.clauses[id_pure].set_dead_for_test(true);
        let mut rescan_polls = 0usize;
        let rescanned = rescan_split_cand(&ix, &x, &run, &mut || {
            rescan_polls += 1;
            true
        })
        .expect("mixed clause still live");
        assert_eq!(rescanned.clause_id as usize, id_mixed);
        assert_eq!(rescanned.prio, 1);
        assert!(rescan_polls >= 1, "long store rescan must poll");
        {
            let mut slot = run.split_slot.lock();
            run.refresh_split_best_locked(&mut slot, Some(rescanned));
        }
        assert!(
            run.has_split_cand
                .load(std::sync::atomic::Ordering::Acquire)
        );
        assert_eq!(
            run.best_split_prio
                .load(std::sync::atomic::Ordering::Acquire),
            1
        );

        x.store.clauses[id_mixed].set_dead_for_test(true);
        let empty = rescan_split_cand(&ix, &x, &run, &mut || true);
        assert!(empty.is_none());
        {
            let mut slot = run.split_slot.lock();
            run.refresh_split_best_locked(&mut slot, empty);
        }
        assert!(
            !run.has_split_cand
                .load(std::sync::atomic::Ordering::Acquire)
        );
        assert_eq!(
            run.best_split_prio
                .load(std::sync::atomic::Ordering::Acquire),
            0
        );
    }

    /// Barrier interleaving race test (design §4.3.2): Worker A validates candidate X
    /// under `root_st`, commits `winner` + `STOP_SPLIT`, and releases `root_st`; a
    /// concurrent root mutator then acquires `root_st`, kills X, and Worker B rescans and
    /// clears `best`. Immutable `winner` guarantees `take_winning_split` still returns X!
    #[test]
    fn barrier_race_immutable_winner_survives_subsumption_and_rescan_clear() {
        use super::super::dl_rules::{SplitCand, SplitMode};
        use std::sync::{Arc, Barrier};

        let mut sig = Sig::new();
        sig.ind("a");
        let (ix, _) = probe_ix(sig);
        let mut run_raw = DlRun::new(false, Default::default());
        run_raw.configure_split(
            SplitMode::ProbeOnly,
            16_384,
            7,
            vec![0, 1].into_boxed_slice(),
            Vec::new().into_boxed_slice(),
        );
        let run = Arc::new(run_raw);
        let cand = SplitCand {
            epoch: 7,
            prio: 2,
            head_len: 2,
            rank_lo: 0,
            rank_hi: 1,
            u_id: 0,
            v_id: 1,
            clause_id: 0,
        };
        run.record_split_cand(cand);

        let root_st = Arc::new(parking_lot::Mutex::new(DlSt::default()));
        let mk = |xl: XLit| match run.lits.lit(xl, |_| None) {
            Made::Lit(l) => l,
            other => panic!("expected literal for {xl:?}, got {other:?}"),
        };
        let eq01 = mk(XLit::Eq(RTerm::C(0), RTerm::C(1)));
        let atom = mk(XLit::Atom(10, RTerm::C(0)));
        {
            let mut st = root_st.lock();
            let _ = st.store.add(Clause::new(Vec::new(), vec![eq01, atom]));
        }

        let after_publish = Arc::new(Barrier::new(2));
        let run_a = run.clone();
        let st_a = root_st.clone();
        let bar_a = after_publish.clone();

        let worker_a = std::thread::spawn(move || {
            let committed = {
                let st = st_a.lock();
                let mut slot = run_a.split_slot.lock();
                let live = slot.best.filter(|c| {
                    st.store
                        .clauses
                        .get(c.clause_id as usize)
                        .is_some_and(|_| !st.store.is_dead(c.clause_id as usize))
                });
                if let Some(c) = live {
                    slot.winner = Some(c);
                    true
                } else {
                    false
                }
            };
            bar_a.wait();
            committed
        });

        after_publish.wait();
        {
            let mut st = root_st.lock();
            st.store.clauses[0].set_dead_for_test(true);
            let rescanned = rescan_split_cand(&ix, &st, &run, &mut || true);
            assert!(rescanned.is_none());
            let mut slot = run.split_slot.lock();
            run.refresh_split_best_locked(&mut slot, rescanned);
            assert!(slot.best.is_none());
            assert_eq!(slot.winner, Some(cand));
        }

        assert!(worker_a.join().unwrap());
        assert_eq!(
            run.take_winning_split(),
            Some(cand),
            "immutable winner must never be clobbered by post-publication subsumption/rescan"
        );
    }

    /// Sol r1 #4: `dl_root::flush` must charge every full `M_SCAN` block of split-candidate
    /// head reads during discovery (never losing 1,024-literal blocks via `Scan::end`'s
    /// `% M_SCAN`), and stop early mid-head under a tight work bound.
    #[test]
    fn flush_charges_full_blocks_for_long_split_candidate_heads_and_stops_under_tight_bound() {
        use super::super::dl_rules::SplitMode;
        use super::super::saturate::{Extra, State};
        use std::sync::atomic::Ordering;

        let mut sig = Sig::new();
        sig.ind("a");
        sig.ind("b");
        let (ix, _) = probe_ix(sig);

        struct WorkSink<'a> {
            dl: &'a DlRun,
            stopped: std::cell::Cell<bool>,
        }
        impl Sink for WorkSink<'_> {
            fn send(&mut self, _: Ex, _: Concl) {}
            fn me(&mut self, _: Concl) {}
            fn dl(&self) -> &DlRun {
                self.dl
            }
            fn worked(&mut self, n: usize) {
                self.dl.count(n);
            }
            fn go_on(&self) -> bool {
                if self.dl.over_work() {
                    self.stopped.set(true);
                    return false;
                }
                !self.stopped.get()
            }
            fn stopped(&self) -> bool {
                self.stopped.get() || self.dl.over_work()
            }
            fn admit_dl(&mut self, _: usize) -> bool {
                true
            }
            fn credit_dl(&mut self, _: usize) {}
            fn commit_dl(&mut self, _: usize, _: usize) {}
        }

        // 1. Exact 1,024-literal head: must charge at least `1024 / WORK_READS == 64` work
        //    units (before the fix, `1024 % 1024 == 0` charged 0 work units!).
        {
            let mut run = DlRun::new(false, Default::default());
            run.configure_split(
                SplitMode::ProbeOnly,
                100_000,
                1,
                vec![0, 1].into_boxed_slice(),
                Vec::new().into_boxed_slice(),
            );
            let mk = |xl: XLit| match run.lits.lit(xl, |_| None) {
                Made::Lit(l) => l,
                other => panic!("expected literal for {xl:?}, got {other:?}"),
            };
            let eq01 = mk(XLit::Eq(RTerm::C(0), RTerm::C(1)));
            let mut head_1024 = Vec::with_capacity(1024);
            for i in 0..1023u32 {
                head_1024.push(mk(XLit::Atom(200 + i, RTerm::C(0))));
            }
            head_1024.push(eq01);
            assert_eq!(head_1024.len(), 1024);

            let mut dl_st = DlSt::default();
            let _ = dl_st.store.add(Clause::new(Vec::new(), head_1024));
            let mut st = State {
                extra: Some(Box::new(Extra {
                    dl: Some(Box::new(dl_st)),
                    ..Extra::default()
                })),
                ..State::default()
            };
            let work_before = run.work();
            let mut sink = WorkSink {
                dl: &run,
                stopped: std::cell::Cell::new(false),
            };
            let _ = flush(&ix, &mut st, &mut sink, 1);
            let delta = run.work().saturating_sub(work_before);
            assert!(
                delta >= 1024 / WORK_READS,
                "1,024-literal head must charge at least {} work units in flush, got {delta}",
                1024 / WORK_READS
            );
            assert!(
                run.has_split_cand.load(Ordering::Acquire),
                "candidate must still be recorded"
            );
        }

        // 2. 2,500-literal head under a tight work bound (cap = 80): `flush` must charge
        //    the first full block before polling and stop early with `interrupted == true`.
        {
            let mut run = DlRun::new(false, Default::default());
            run.set_work_limit(80);
            run.configure_split(
                SplitMode::ProbeOnly,
                100_000,
                2,
                vec![0, 1].into_boxed_slice(),
                Vec::new().into_boxed_slice(),
            );
            let mk = |xl: XLit| match run.lits.lit(xl, |_| None) {
                Made::Lit(l) => l,
                other => panic!("expected literal for {xl:?}, got {other:?}"),
            };
            let eq01 = mk(XLit::Eq(RTerm::C(0), RTerm::C(1)));
            let mut head_2500 = Vec::with_capacity(2500);
            for i in 0..2499u32 {
                head_2500.push(mk(XLit::Atom(200 + i, RTerm::C(0))));
            }
            head_2500.push(eq01);

            let mut dl_st = DlSt::default();
            let _ = dl_st.store.add(Clause::new(Vec::new(), head_2500));
            let mut st = State {
                extra: Some(Box::new(Extra {
                    dl: Some(Box::new(dl_st)),
                    ..Extra::default()
                })),
                ..State::default()
            };
            // Pre-charge 20 work units so the first 64-unit block (total 84 > 80) trips
            // `over_work()` during the first periodic poll inside `disj_const_eq`!
            run.count(20);
            let mut sink = WorkSink {
                dl: &run,
                stopped: std::cell::Cell::new(false),
            };
            let _ = flush(&ix, &mut st, &mut sink, 1);
            assert!(
                run.over_work(),
                "first 1,024-literal block must trip work bound (work={})",
                run.work()
            );
            assert!(
                st.extra
                    .as_ref()
                    .and_then(|e| e.dl.as_deref())
                    .is_some_and(|x| x.store.interrupted),
                "early termination mid-head must mark root store interrupted"
            );
        }
    }

    #[test]
    fn the_edged_replay_polls_the_bounds_over_the_clauses_it_leaves_out() {
        // A unit e1 of the context z that had its edge to w replays Pred over the 2,000
        // clauses that w sent. Each has a body atom outside e1's core, so the filtered
        // replay and the control that replays nothing leave all of them out, and neither
        // runs Pred. The scan of the clauses still checks the run's bounds: a run past them
        // stops it part way and leaves the context open, and within them it leaves out
        // every clause (item 1232).
        let mut s = Sig::new();
        let [a, b, z] = ["A", "B", "Z"].map(|n| s.class(n));
        let r = s.role("r");
        let e1 = s.some_h(r, a);
        let (ix, _) = probe_ix(s);
        let w = dix(&ix).hyp[&e1];
        const CLAUSES: usize = 2000;
        for mode in [1u8, 2] {
            for refuse in [false, true] {
                super::super::dl_rules::with_late_unit_mode_override(2, || {
                    super::super::dl_rules::with_late_edged_mode_override(mode, || {
                        let run = DlRun::new(false, Default::default());
                        let mut out = Stops::new(&run);
                        out.refuse = refuse;
                        let mut st = State {
                            init: true,
                            ..State::default()
                        };
                        let cids: Vec<u32> = (0..CLAUSES)
                            .map(|_| {
                                run.table
                                    .push(Clause::new(vec![Lit::x(b)], vec![Lit::x(a)]))
                            })
                            .collect();
                        ds(&mut st).pred_in.insert(w, cids);
                        ds(&mut st).insert_edge(e1, w);
                        st.subs.insert(e1);
                        let _ = super::super::dl_rules::take_edged_skips();
                        let mut g = Guard::new(&mut out);
                        let mut found = Found::default();
                        let went = super::super::dl_rules::late(
                            &ix,
                            z,
                            &mut st,
                            e1,
                            w,
                            "unit-edge",
                            true,
                            &mut found,
                            &mut g,
                        );
                        drop(found);
                        drop(g);
                        let skips = super::super::dl_rules::take_edged_skips();
                        let tag = format!("mode {mode} refuse {refuse}");
                        assert_eq!(went, !refuse, "{tag}");
                        assert_eq!(st.interrupted, refuse, "{tag}");
                        assert_eq!(run.work(), 0, "{tag}");
                        if refuse {
                            assert!(out.polls.get() > 0, "{tag}");
                            assert!(skips > 0 && skips < CLAUSES, "{tag}: {skips} skips");
                        } else {
                            assert_eq!(skips, CLAUSES, "{tag}");
                        }
                    })
                });
            }
        }
    }

    #[test]
    fn the_edged_replay_polls_inside_one_wide_clause() {
        // One clause that w sent has 5,000 body atoms outside e1's core, so the filtered
        // replay reads them all and leaves the clause out. The meter checks the run's bounds
        // between those reads, so no more than METER_CHECK of them pass between two checks,
        // and a run that the first check lets on and the second stops ends inside the clause
        // and leaves the context open (item 1232).
        let mut s = Sig::new();
        let [a, z] = ["A", "Z"].map(|n| s.class(n));
        let bs: Vec<Ex> = (0..5000).map(|i| s.class(&format!("B{i}"))).collect();
        let r = s.role("r");
        let e1 = s.some_h(r, a);
        let (ix, _) = probe_ix(s);
        let w = dix(&ix).hyp[&e1];
        for refuse in [false, true] {
            super::super::dl_rules::with_late_unit_mode_override(2, || {
                super::super::dl_rules::with_late_edged_mode_override(1, || {
                    let run = DlRun::new(false, Default::default());
                    let mut out = Stops::new(&run);
                    out.refuse = refuse;
                    out.after = 1;
                    let mut st = State {
                        init: true,
                        ..State::default()
                    };
                    let body: Vec<Lit> = bs.iter().map(|&b| Lit::x(b)).collect();
                    let cid = run.table.push(Clause::new(body, vec![Lit::x(a)]));
                    ds(&mut st).pred_in.insert(w, vec![cid]);
                    ds(&mut st).insert_edge(e1, w);
                    st.subs.insert(e1);
                    let _ = super::super::dl_rules::take_edged_skips();
                    let _ = super::super::dl_rules::meter_probe::take_gap();
                    let mut g = Guard::new(&mut out);
                    let mut found = Found::default();
                    let went = super::super::dl_rules::late(
                        &ix,
                        z,
                        &mut st,
                        e1,
                        w,
                        "unit-edge",
                        true,
                        &mut found,
                        &mut g,
                    );
                    drop(found);
                    drop(g);
                    let gap = super::super::dl_rules::meter_probe::take_gap();
                    let skips = super::super::dl_rules::take_edged_skips();
                    let tag = format!("refuse {refuse}");
                    assert!(gap <= METER_CHECK, "{tag}: {gap} reads between checks");
                    assert_eq!(went, !refuse, "{tag}");
                    assert_eq!(st.interrupted, refuse, "{tag}");
                    assert_eq!(run.work(), 0, "{tag}");
                    if refuse {
                        assert_eq!(out.polls.get(), 2, "{tag}");
                        assert_eq!(skips, 0, "{tag}");
                    } else {
                        assert!(out.polls.get() >= 4, "{tag}: {} polls", out.polls.get());
                        assert_eq!(skips, 1, "{tag}");
                    }
                })
            });
        }
    }

    #[test]
    fn the_replay_polls_inside_one_wide_clause_of_constants() {
        // With shared root facts, the replay leaves out a clause that w sent whose literals
        // are all ground. One such clause has an empty body and 3,000 head atoms over the
        // constant b. The scan of its head checks the run's bounds between its reads, so no
        // more than METER_CHECK of them pass between two checks, a run that the first check
        // lets on and the second stops ends inside the clause, and Pred never runs (item
        // 1232).
        let mut s = Sig::new();
        let nb = s.ind("b");
        let [a, z] = ["A", "Z"].map(|n| s.class(n));
        let hs: Vec<Ex> = (0..3000).map(|i| s.class(&format!("H{i}"))).collect();
        let r = s.role("r");
        let e1 = s.some_h(r, a);
        let (ix, _) = probe_ix(s);
        let w = dix(&ix).hyp[&e1];
        let RTerm::C(ub) = c(nb, &ix) else {
            unreachable!()
        };
        for refuse in [false, true] {
            super::super::dl_rules::with_late_unit_mode_override(2, || {
                let run = DlRun::new(false, Default::default()).with_shared_facts(true);
                let mut out = Stops::new(&run);
                out.refuse = refuse;
                out.after = 1;
                let mut st = State {
                    init: true,
                    ..State::default()
                };
                let head: Vec<Lit> = hs.iter().map(|&h| atom(&ix, &out, h, ub)).collect();
                let cid = run.table.push(Clause::new(Vec::new(), head));
                ds(&mut st).pred_in.insert(w, vec![cid]);
                ds(&mut st).insert_edge(e1, w);
                let _ = super::super::dl_rules::meter_probe::take_gap();
                let mut g = Guard::new(&mut out);
                let mut found = Found::default();
                let went = super::super::dl_rules::late(
                    &ix, z, &mut st, e1, w, "edge", false, &mut found, &mut g,
                );
                drop(found);
                drop(g);
                let gap = super::super::dl_rules::meter_probe::take_gap();
                let tag = format!("refuse {refuse}");
                assert!(gap <= METER_CHECK, "{tag}: {gap} reads between checks");
                assert_eq!(went, !refuse, "{tag}");
                assert_eq!(st.interrupted, refuse, "{tag}");
                assert_eq!(run.work(), 0, "{tag}");
                if refuse {
                    assert_eq!(out.polls.get(), 2, "{tag}");
                } else {
                    assert!(out.polls.get() >= 2, "{tag}: {} polls", out.polls.get());
                }
            });
        }
    }

    #[test]
    fn the_closure_check_counts_a_fresh_promotion_to_the_root() {
        // An empty-core hypothetical context z caches the successor's clause `→ B(b)` before
        // any edge, and its edge to the successor opens with the replay off, so Pred never
        // runs. Pred over the edge gives the ground fact, which `derive` promotes to the
        // root without storing a clause or deriving a unit, and the check counts it as the
        // only conclusion left out. With the replay on, the same edge makes the promotion
        // and the check finds the context closed.
        let mut s = Sig::new();
        let nb = s.ind("b");
        let [a, b, z] = ["A", "B", "Z"].map(|n| s.class(n));
        let r = s.role("r");
        let e1 = s.some_h(r, a);
        let (ix, _) = probe_ix(s);
        let w = dix(&ix).hyp[&e1];
        let RTerm::C(ub) = c(nb, &ix) else {
            unreachable!()
        };
        for mode in [0u8, 2] {
            super::super::dl_rules::with_late_unit_mode_override(mode, || {
                let run = DlRun::new(false, Default::default());
                let mut out = Probe {
                    run: &run,
                    sent: Vec::new(),
                    mine: Vec::new(),
                };
                let mut st = State {
                    init: true,
                    ..State::default()
                };
                ds(&mut st).empty_core = true;
                let lb = atom(&ix, &out, b, ub);
                let cid = run.table.push(Clause::new(Vec::new(), vec![lb]));
                assert!(super::super::dl_rules::pred_c(
                    &ix, z, &mut st, w, cid, &mut out
                ));
                ds(&mut st).insert_edge(e1, w);
                let mut g = Guard::new(&mut out);
                let mut found = Found::default();
                super::super::dl_rules::late(
                    &ix, z, &mut st, e1, w, "edge", false, &mut found, &mut g,
                );
                drain_admitted(&ix, &mut st, found, &mut g);
                drop(g);
                let held = dl(&st).unwrap().promoted.contains(&[lb][..]);
                assert_eq!(held, mode != 0, "mode {mode}: the edge's own promotion");
                let stored = dl(&st).unwrap().store.clauses.len();
                let iso = run.audit_copy();
                let f = super::super::dl_rules::pred_audit(&ix, z, &st, &iso);
                assert!(!f.interrupted, "mode {mode}: {f:?}");
                assert_eq!(f.replayed, 1, "mode {mode}: {f:?}");
                assert_eq!((f.clauses, f.units), (0, 0), "mode {mode}: {f:?}");
                assert_eq!(f.facts, usize::from(mode == 0), "mode {mode}: {f:?}");
                assert_eq!(f.first.is_some(), mode == 0, "mode {mode}: {f:?}");
                // the check leaves the context and the run it read as they were
                assert_eq!(dl(&st).unwrap().promoted.contains(&[lb][..]), held);
                assert_eq!(dl(&st).unwrap().store.clauses.len(), stored);
                assert_eq!(run.table.len(), iso.table.len() - usize::from(mode == 0));
            });
        }
    }

    #[test]
    fn nom_edge_buffer_growth_admits_moving_reallocation_peak() {
        // Five matching processed edges S(o, x) force `edges` in `count::nom` to grow from
        // capacity 4 to 8. A moving reallocation briefly holds 4 + 8 = 12 pivots (96 bytes),
        // so a memory cap between 8 pivots (64 bytes) and 11 pivots (88 bytes) must reject
        // the growth, while a cap of 12 pivots (96 bytes) admits it and sees peak >= 96.
        struct CapSink<'a> {
            run: &'a DlRun,
            cap: usize,
            held: usize,
            peak: usize,
            refused: bool,
        }
        impl Sink for CapSink<'_> {
            fn send(&mut self, _: Ex, _: Concl) {}
            fn me(&mut self, _: Concl) {}
            fn dl(&self) -> &DlRun {
                self.run
            }
            fn reserve_data(&mut self, bytes: usize) -> bool {
                if self.held.saturating_add(bytes) > self.cap {
                    self.refused = true;
                    return false;
                }
                self.held += bytes;
                self.peak = self.peak.max(self.held);
                true
            }
            fn release_data(&mut self, bytes: usize) {
                self.held -= bytes;
            }
            fn stopped(&self) -> bool {
                self.refused
            }
            fn go_on(&self) -> bool {
                !self.refused
            }
        }

        let mut s = Sig::new();
        let no = s.ind("o");
        let guard = s.class("G");
        let r = s.role("r");
        let ds_cls: Vec<Ex> = (0..5).map(|k| s.class(&format!("D{k}"))).collect();
        s.dl.counting = true;
        // n = 13 (> AT_MOST_WIDEST) exits `nom_emit` immediately without allocating a product,
        // so the budget probe observes `edges`'s own growth peak in isolation.
        s.dl.atmost.push((guard, 13, r, TOP));
        let (ix, _) = probe_ix(s);
        let inv = inv_of(&ix, dix(&ix));
        let o = c(no, &ix);
        let run = DlRun::new(false, Default::default());
        let l_role = match run.lits.lit(XLit::Role(r, o, RTerm::X), inv) {
            Made::Lit(l) => l,
            _ => unreachable!(),
        };
        let mut st = State {
            init: true,
            ..State::default()
        };
        let mut probe = Probe {
            run: &run,
            sent: Vec::new(),
            mine: Vec::new(),
        };
        let ord = Rooted {
            ix: &ix,
            lits: &run.lits,
            inv: &inv,
            ground_total: super::super::dl_clause::ground_total(),
            total_named: false,
        };
        for &d_cls in &ds_cls {
            let ld = Lit::x(d_cls);
            assert!(
                ds(&mut st)
                    .store
                    .add(Clause::new(Vec::new(), vec![l_role, ld]))
                    .is_some()
            );
        }
        let mut maxima = Vec::new();
        while let Some(id) = ds(&mut st).store.next(&ix, Some(&ord), &mut maxima) {
            index_consts(&ix, ds(&mut st), &maxima, id, &mut probe);
        }

        let pivot = std::mem::size_of::<(u32, Lit)>();
        let prem: Side = (Vec::new(), Vec::new());

        // Cap at 11 pivots: enough for 8 pivots (64 B) but below 4 + 8 = 12 pivots (96 B).
        let mut tight = CapSink {
            run: &run,
            cap: 11 * pivot,
            held: 0,
            peak: 0,
            refused: false,
        };
        let mut found = Found::default();
        let mut g = Guard::new(&mut tight);
        let ok = count::nom(&ix, &st, XLit::Atom(guard, o), &prem, &mut found, &mut g);
        drop(g);
        assert!(!ok, "5th edge must not fit below 12-pivot overlap peak");
        assert!(
            tight.refused,
            "edge-buffer growth must be refused by budget"
        );
        assert_eq!(tight.held, 0, "guard must release all scratch on refusal");

        // Uncapped probe must observe at least the 12-pivot overlap peak.
        let mut loose = CapSink {
            run: &run,
            cap: usize::MAX,
            held: 0,
            peak: 0,
            refused: false,
        };
        let mut found = Found::default();
        let mut g = Guard::new(&mut loose);
        assert!(count::nom(
            &ix,
            &st,
            XLit::Atom(guard, o),
            &prem,
            &mut found,
            &mut g
        ));
        drop(g);
        assert!(
            loose.peak >= 12 * pivot,
            "expected overlap peak >= {} bytes, saw {}",
            12 * pivot,
            loose.peak
        );
    }

    #[test]
    fn pure_top_universals_skip_per_constant_seeding_and_preserve_range_and_transitive_entailments()
    {
        use std::fmt::Write as _;

        // 30 named individuals and 20 ObjectPropertyRange axioms (which normalize to
        // `⊤ ⊑ ∀r_i.R_i`), plus a transitive property range `⊤ ⊑ ∀t.Tgt` (which generates a
        // `Node::Fresh` automaton state reachable from `⊤`). Pure top-universals stay out of
        // per-constant root seeding while `on_role` still applies `dx.top_alls` on every
        // constant role atom and transitive chain.
        let mut src = String::from(
            "Prefix(:=<http://ex.org/>) Ontology(
                SubClassOf(:Seed ObjectUnionOf(:P :Q))
                TransitiveObjectProperty(:t)
                ObjectPropertyRange(:t :Tgt)
                ObjectPropertyAssertion(:t :i0 :i1)
                ObjectPropertyAssertion(:t :i1 :i2)
                ObjectPropertyAssertion(:r0 :i0 :i3)
                SubClassOf(:Src ObjectSomeValuesFrom(:r1 :Fill))
                ClassAssertion(:Src :i4)
                EquivalentClasses(:TgtCheck ObjectOneOf(:i2))
                EquivalentClasses(:R0Check ObjectOneOf(:i3))
                SubClassOf(ObjectSomeValuesFrom(:r1 :R1) :HasR1)
            ",
        );
        for k in 0..20 {
            writeln!(
                src,
                "SubClassOf(owl:Thing ObjectAllValuesFrom(:r{k} :R{k}))"
            )
            .unwrap();
        }
        for i in 0..30 {
            writeln!(src, "ClassAssertion(:Seed :i{i})").unwrap();
        }
        src.push(')');
        let doc = crate::ofn_read::parse(&src).unwrap();

        // Check DlIx tables and byte accounting directly.
        let mut it = super::super::index::Interner::new();
        let mut ax = super::super::index::Axioms::default();
        let kinds: Vec<_> = doc.axioms.iter().map(|a| &a.kind).collect();
        for kind in &kinds {
            super::super::index::normalize(kind, &mut it, &mut ax);
        }
        let (_, dl_ax) = super::super::dl_norm::normalize(
            &kinds,
            &mut it,
            &mut ax,
            None,
            &|| false,
            super::super::dl_norm::Allowed {
                rooted: true,
                counting: true,
                ..Default::default()
            },
        )
        .unwrap()
        .unwrap();
        ax.dl = Some(Box::new(dl_ax));
        let ix = Index::build(&ax, &mut it, None, &|| false).unwrap();
        let dx = dix(&ix);
        assert!(
            dx.top_pure_univ.len() >= 21,
            "expected at least 21 pure top universals (20 ranges + transitive), got {}",
            dx.top_pure_univ.len()
        );
        assert!(
            dx.top_alls.len() >= 21,
            "expected top_alls to hold all pure top universals, got {}",
            dx.top_alls.len()
        );
        assert!(
            dx.top_emit.iter().all(|&e| !dx.is_top_pure_univ(e)),
            "top_emit must exclude pure top universals"
        );
        let polled = dx.bytes_poll(&mut |_| Ok::<(), ()>(())).unwrap();
        assert!(polled >= dx.logical_bytes());

        // Classify end-to-end and verify exact entailments + reduced root work.
        let limits = super::super::Limits {
            threads: 1,
            rooted: true,
            rooted_decline: false,
            ..super::super::Limits::default()
        };
        let mut k = super::super::Classifier::of(&doc.axioms);
        let res = k.classify(&limits).unwrap();
        assert!(res.complete);
        assert_eq!(k.excluded().len(), 0);
        let cls = |n: &str| crate::model::Class::new(format!("http://ex.org/{n}"));
        assert!(
            res.taxonomy.is_subclass(&cls("TgtCheck"), &cls("Tgt")),
            "transitive top range must propagate to :i2"
        );
        assert!(
            res.taxonomy.is_subclass(&cls("R0Check"), &cls("R0")),
            "direct top range must propagate to :i3"
        );
        assert!(
            res.taxonomy.is_subclass(&cls("Src"), &cls("HasR1")),
            "top range must apply on existential successor too"
        );

        // Also check `ObjectPropertyRange(:bad owl:Nothing)` still detects inconsistency.
        let bad_doc = crate::ofn_read::parse(
            "Prefix(:=<http://ex.org/>) Ontology(
                SubClassOf(:A ObjectUnionOf(:B :C))
                ObjectPropertyRange(:bad owl:Nothing)
                ObjectPropertyAssertion(:bad :a :b)
            )",
        )
        .unwrap();
        let mut kb = super::super::Classifier::of(&bad_doc.axioms);
        let bad_res = kb.classify(&limits).unwrap();
        assert!(bad_res.complete);
        assert!(
            !bad_res.consistent,
            "top range owl:Nothing must trigger inconsistency"
        );
    }

    #[test]
    fn non_pure_top_universals_stay_emitted_for_counting_and_disjunctions() {
        // When a `Forall` reachable from `owl:Thing` also appears as the body of a
        // disjunctive clause or as a qualified at-most filler, `is_pure` must reject it so
        // it remains in `top_emit` and preserves exact entailments.
        let doc = crate::ofn_read::parse(
            "Prefix(:=<http://ex.org/>) Ontology(
                ObjectPropertyRange(:r :B)
                SubClassOf(ObjectAllValuesFrom(:r :B) ObjectUnionOf(:X :Y))
                SubClassOf(:X :Goal)
                SubClassOf(:Y :Goal)
                EquivalentClasses(:ICheck ObjectOneOf(:a))
                ClassAssertion(:A :a)
            )",
        )
        .unwrap();
        let limits = super::super::Limits {
            threads: 1,
            rooted: true,
            rooted_decline: false,
            ..super::super::Limits::default()
        };
        let mut k = super::super::Classifier::of(&doc.axioms);
        let res = k.classify(&limits).unwrap();
        assert!(res.complete);
        let cls = |n: &str| crate::model::Class::new(format!("http://ex.org/{n}"));
        assert!(
            res.taxonomy.is_subclass(&cls("ICheck"), &cls("Goal")),
            "non-pure top universal must remain emitted so disjunctive consequence fires on :a"
        );
    }

    #[test]
    fn on_role_top_alls_polls_bounds_and_stops_cleanly() {
        // 1. With 2,500 pure top-universals on unrelated roles, `on_role` on `r0` must look up
        // only `r0`'s role range instead of scanning all 2,500 pairs.
        let mut s = Sig::new();
        let na = s.ind("a");
        let nb = s.ind("b");
        let r0 = s.role("r0");
        for i in 0..2500 {
            let ri = s.role(&format!("p{i}"));
            let ci = s.class(&format!("T{i}"));
            let u = s.all(ri, ci);
            s.sub(TOP, u);
        }
        let (ix, _) = probe_ix(s);
        let dx = dix(&ix);
        assert_eq!(dx.top_alls.len(), 2500);
        let RTerm::C(ua) = c(na, &ix) else {
            unreachable!()
        };
        let RTerm::C(ub) = c(nb, &ix) else {
            unreachable!()
        };
        {
            let run = DlRun::new(false, Default::default());
            let mut out = Stops::new(&run);
            let st = State {
                init: true,
                ..State::default()
            };
            let _ = super::super::dl_rules::meter_probe::take();
            let mut g = Guard::new(&mut out);
            let mut found = Found::default();
            let ok = on_role(
                &ix,
                &st,
                &mut g,
                r0,
                ua,
                RTerm::C(ub),
                &unit(),
                &mut found,
                false,
            );
            drop(found);
            drop(g);
            let (reads, _, _) = super::super::dl_rules::meter_probe::take();
            assert!(ok);
            assert!(
                reads < 32,
                "unrelated role lookup must be selective, not linear scan: reads={reads}"
            );
        }

        // 2. With 2,500 pure top-universals on a matching superrole, `on_role` must poll
        // cooperatively and stop cleanly once `go_on()` returns false.
        let mut s2 = Sig::new();
        let na2 = s2.ind("a");
        let nb2 = s2.ind("b");
        let sub_r = s2.role("sub_r");
        let sup_r = s2.role("sup_r");
        s2.ax.role_subs.push((sub_r, sup_r));
        for i in 0..2500 {
            let ci = s2.class(&format!("M{i}"));
            let u = s2.all(sup_r, ci);
            s2.sub(TOP, u);
        }
        let (ix2, _) = probe_ix(s2);
        let dx2 = dix(&ix2);
        assert_eq!(dx2.top_alls.len(), 2500);
        let RTerm::C(ua2) = c(na2, &ix2) else {
            unreachable!()
        };
        let RTerm::C(ub2) = c(nb2, &ix2) else {
            unreachable!()
        };
        for refuse in [false, true] {
            let run = DlRun::new(false, Default::default());
            let mut out = Stops::new(&run);
            out.refuse = refuse;
            out.after = 1;
            let st = State {
                init: true,
                ..State::default()
            };
            let _ = super::super::dl_rules::meter_probe::take_gap();
            let mut g = Guard::new(&mut out);
            let mut found = Found::default();
            let ok = on_role(
                &ix2,
                &st,
                &mut g,
                sub_r,
                ua2,
                RTerm::C(ub2),
                &unit(),
                &mut found,
                false,
            );
            drop(found);
            drop(g);
            let gap = super::super::dl_rules::meter_probe::take_gap();
            assert!(gap <= METER_CHECK, "refuse={refuse}: gap={gap}");
            assert_eq!(ok, !refuse, "refuse={refuse}");
            assert!(out.polls.get() >= 1, "refuse={refuse}");
        }
    }

    #[test]
    fn on_role_top_alls_matches_superrole_and_inverse() {
        // 1. Direct `on_role` check on a fixture with zero ordinary role-range entries where
        // both the forward superrole pair `(sup, SupRange)` and the inverse superrole pair
        // `(sup_inv, SupDom)` live solely in `dx.top_alls`.
        let mut s = Sig::new();
        let na = s.ind("a");
        let nb = s.ind("b");
        let sup_range = s.class("SupRange");
        let sup_dom = s.class("SupDom");
        let sub_r = s.role("sub");
        let sup_r = s.role("sup");
        let sub_inv =
            s.it.role(RoleName::Inverse(ObjectProperty::new("urn:t:sub")));
        let sup_inv =
            s.it.role(RoleName::Inverse(ObjectProperty::new("urn:t:sup")));
        s.ax.role_subs.push((sub_r, sup_r));
        s.ax.role_subs.push((sub_inv, sup_inv));
        let u_fwd = s.all(sup_r, sup_range);
        let u_inv = s.all(sup_inv, sup_dom);
        s.sub(TOP, u_fwd);
        s.sub(TOP, u_inv);
        let (ix, _) = probe_ix(s);
        let dx = dix(&ix);
        assert!(
            ix.roles.range.iter().all(|r| r.is_none()),
            "fixture must have no ordinary role-range entries"
        );
        assert!(ix.roles.sub(sub_r, sup_r));
        assert!(ix.roles.sub(sub_inv, sup_inv));
        assert!(dx.top_alls.contains(&(sup_r, sup_range)));
        assert!(dx.top_alls.contains(&(sup_inv, sup_dom)));

        let RTerm::C(ua) = c(na, &ix) else {
            unreachable!()
        };
        let RTerm::C(ub) = c(nb, &ix) else {
            unreachable!()
        };
        let inv_fn = |r: Role| dx.inv(&ix, r);
        let check_emits = |role: Role, src: u32, dst: u32, expected: Ex| {
            let run = DlRun::new(false, Default::default());
            let mut out = Stops::new(&run);
            let st = State {
                init: true,
                ..State::default()
            };
            let mut g = Guard::new(&mut out);
            let mut found = Found::default();
            assert!(on_role(
                &ix,
                &st,
                &mut g,
                role,
                src,
                RTerm::C(dst),
                &unit(),
                &mut found,
                false,
            ));
            let emitted = found.one_sides().iter().any(|side| {
                side.0.is_empty()
                    && side.1.iter().any(|&l| {
                        g.dl().lits.view(l, inv_fn) == XLit::Atom(expected, RTerm::C(dst))
                    })
            });
            drop(found);
            drop(g);
            assert!(
                emitted,
                "expected on_role({role}, {src}, {dst}) to emit Atom({expected}, C({dst})) from top_alls"
            );
        };
        check_emits(sub_r, ua, ub, sup_range);
        check_emits(sub_inv, ub, ua, sup_dom);

        // 2. End-to-end taxonomy check using explicit `owl:Thing ⊑ ∀r.C` restrictions (no
        // `ObjectPropertyRange` or `ObjectPropertyDomain` entries): both `B ⊑ SupRange` (via
        // forward superrole) and `A ⊑ SupDom` (via inverse superrole) must be derived.
        let doc = crate::ofn_read::parse(
            "Prefix(:=<http://ex.org/>) Ontology(
                SubClassOf(:Trigger ObjectUnionOf(:X :Y))
                SubObjectPropertyOf(:sub :sup)
                InverseObjectProperties(:sup :supInv)
                SubClassOf(owl:Thing ObjectAllValuesFrom(:sup :SupRange))
                SubClassOf(owl:Thing ObjectAllValuesFrom(:supInv :SupDom))
                ObjectPropertyAssertion(:sub :a :b)
                EquivalentClasses(:A ObjectOneOf(:a))
                EquivalentClasses(:B ObjectOneOf(:b))
            )",
        )
        .unwrap();
        let limits = super::super::Limits {
            threads: 1,
            rooted: true,
            rooted_decline: false,
            ..super::super::Limits::default()
        };
        let mut k = super::super::Classifier::of(&doc.axioms);
        let res = k.classify(&limits).unwrap();
        assert!(res.complete);
        let cls = |n: &str| crate::model::Class::new(format!("http://ex.org/{n}"));
        assert!(
            res.taxonomy.is_subclass(&cls("B"), &cls("SupRange")),
            "superrole top universal must propagate to :b"
        );
        assert!(
            res.taxonomy.is_subclass(&cls("A"), &cls("SupDom")),
            "inverse superrole top universal must propagate to :a"
        );
    }

    #[test]
    fn nom_partner_pruning_charges_work_and_stops_when_cancelled() {
        // 256 pairwise-incomparable partner clauses S(o, x) ∨ D_k(x) force quadratic pruning
        // (~32,640 comparisons = >= 2,040 work units at 16 reads/unit).
        // Edge collection (<= 1 + 256 + 512), eq creation (1), sizing (256 * 3), side copies
        // (256 * 5), base copy (1), and pruning's `look` pass (256 * 2) total at most 3,331
        // reads (<= 209 work units). Setting the cap 250 units above that upper bound
        // completes copying in full and can only trip inside `prune_with`'s quadratic
        // comparison loop.
        use super::super::dl_rules::WORK_READS;

        struct WorkCapSink<'a> {
            run: &'a DlRun,
            work_cap: usize,
            work: usize,
            held: usize,
            stopped: bool,
        }
        impl Sink for WorkCapSink<'_> {
            fn send(&mut self, _: Ex, _: Concl) {}
            fn me(&mut self, _: Concl) {}
            fn dl(&self) -> &DlRun {
                self.run
            }
            fn worked(&mut self, n: usize) {
                self.work += n;
                if self.work >= self.work_cap {
                    self.stopped = true;
                }
            }
            fn go_on(&self) -> bool {
                !self.stopped
            }
            fn stopped(&self) -> bool {
                self.stopped
            }
            fn reserve_data(&mut self, bytes: usize) -> bool {
                self.held += bytes;
                true
            }
            fn release_data(&mut self, bytes: usize) {
                self.held -= bytes;
            }
        }

        let n_partners = 256usize;
        let mut s = Sig::new();
        let no = s.ind("o");
        let guard = s.class("G");
        let r = s.role("r");
        let ds_cls: Vec<Ex> = (0..n_partners).map(|k| s.class(&format!("P{k}"))).collect();
        s.dl.counting = true;
        s.dl.atmost.push((guard, 1, r, TOP));
        let (ix, _) = probe_ix(s);
        let inv = inv_of(&ix, dix(&ix));
        let o = c(no, &ix);
        let run = DlRun::new(false, Default::default());
        let l_role = match run.lits.lit(XLit::Role(r, o, RTerm::X), inv) {
            Made::Lit(l) => l,
            _ => unreachable!(),
        };
        let mut st = State {
            init: true,
            ..State::default()
        };
        let mut probe = Probe {
            run: &run,
            sent: Vec::new(),
            mine: Vec::new(),
        };
        let ord = Rooted {
            ix: &ix,
            lits: &run.lits,
            inv: &inv,
            ground_total: super::super::dl_clause::ground_total(),
            total_named: false,
        };
        for &d_cls in &ds_cls {
            let ld = Lit::x(d_cls);
            assert!(
                ds(&mut st)
                    .store
                    .add(Clause::new(Vec::new(), vec![l_role, ld]))
                    .is_some()
            );
        }
        let mut maxima = Vec::new();
        while let Some(id) = ds(&mut st).store.next(&ix, Some(&ord), &mut maxima) {
            index_consts(&ix, ds(&mut st), &maxima, id, &mut probe);
        }

        // Upper bound on all reads before pairwise pruning comparisons (edge collection +
        // sizing + side copies + base copy + `look` signature/order scan).
        let pre_comparison_reads_upper =
            1 + n_partners * 3 + 1 + n_partners * 3 + n_partners * 5 + 1 + n_partners * 2;
        let pre_comparison_work_upper = pre_comparison_reads_upper.div_ceil(WORK_READS);
        let comparison_pairs = n_partners * (n_partners - 1) / 2;
        let min_comparison_work = comparison_pairs / WORK_READS;

        let prem: Side = (Vec::new(), Vec::new());

        // Uncapped run must complete and charge at least the quadratic comparison work.
        let mut uncapped = WorkCapSink {
            run: &run,
            work_cap: usize::MAX,
            work: 0,
            held: 0,
            stopped: false,
        };
        let mut uncapped_found = Found::default();
        let mut g_uncapped = Guard::new(&mut uncapped);
        let ok_uncapped = count::nom(
            &ix,
            &st,
            XLit::Atom(guard, o),
            &prem,
            &mut uncapped_found,
            &mut g_uncapped,
        );
        drop(g_uncapped);
        assert!(ok_uncapped, "uncapped Nom partner pruning must complete");
        assert!(!uncapped.stopped);
        assert!(
            uncapped.work >= min_comparison_work,
            "uncapped Nom pruning must charge quadratic comparison work (>= {min_comparison_work}, saw {})",
            uncapped.work
        );

        // Capped run strictly above the full copy + `look` work upper bound and well below
        // full quadratic pruning must stop inside `prune_with`'s pairwise comparisons.
        let work_cap = pre_comparison_work_upper + 250;
        assert!(
            work_cap < uncapped.work,
            "cap ({work_cap}) must sit below uncapped pruning work ({})",
            uncapped.work
        );
        let mut sink = WorkCapSink {
            run: &run,
            work_cap,
            work: 0,
            held: 0,
            stopped: false,
        };
        let mut found = Found::default();
        let mut g = Guard::new(&mut sink);
        let ok = count::nom(&ix, &st, XLit::Atom(guard, o), &prem, &mut found, &mut g);
        drop(g);
        assert!(
            !ok,
            "high-fanout Nom partner pruning must stop when work cap trips during comparisons (work={})",
            sink.work
        );
        assert!(sink.stopped, "sink work cap must have tripped");
        assert_eq!(
            sink.work, work_cap,
            "refusal must occur promptly at comparison work cap {work_cap}, saw {}",
            sink.work
        );
        assert!(
            sink.work > pre_comparison_work_upper && sink.work < uncapped.work,
            "refusal (work={}) must happen after copying (<= {pre_comparison_work_upper}) and before full pruning ({})",
            sink.work,
            uncapped.work
        );
        assert_eq!(sink.held, 0, "all scratch must be released on stop");
    }

    #[test]
    fn root_flush_seeds_aux_constant_introduced_without_redge_or_rfact() {
        // An auxiliary constant `u >= nom.first()` can enter the root's clause store via
        // `PredC` / `root_pred` without any context ever sending `REdge(_, u)` or `RFact`.
        // `dl_root::flush` must call `seed_aux` for `u` when the clause is processed so that
        // `owl:Thing` consequences (such as `TOP ⊑ M`) are derived at `u` in the root.
        let mut s = Sig::new();
        let _no = s.ind("o");
        let m = s.class("M");
        let a = s.class("A");
        let r = s.role("r");
        s.sub(TOP, m);
        s.dl.counting = true;
        s.dl.atmost.push((TOP, 1, r, TOP));
        let (ix, _) = probe_ix(s);
        let aux = dix(&ix).nom.as_deref().expect("NomIx").first();
        assert!(aux > 0);
        let inv = inv_of(&ix, dix(&ix));
        let run = DlRun::new(false, Default::default());
        let la = match run.lits.lit(XLit::Atom(a, RTerm::C(aux)), inv) {
            Made::Lit(l) => l,
            _ => unreachable!(),
        };
        let lm = match run.lits.lit(XLit::Atom(m, RTerm::C(aux)), inv) {
            Made::Lit(l) => l,
            _ => unreachable!(),
        };
        let mut st = State {
            init: true,
            ..State::default()
        };
        assert!(
            ds(&mut st)
                .store
                .add(Clause::new(Vec::new(), vec![la]))
                .is_some()
        );
        let mut out = Probe {
            run: &run,
            sent: Vec::new(),
            mine: Vec::new(),
        };
        let popped = flush(&ix, &mut st, &mut out, 16);
        assert!(popped >= 1);
        let x = dl(&st).expect("root dl state");
        assert!(
            x.root
                .as_deref()
                .is_some_and(|r| r.seeded_aux.contains(&aux)),
            "dl_root::flush must record auxiliary constant {aux} in seeded_aux"
        );
        assert!(
            x.store
                .live_clauses()
                .any(|e| e.c.body().is_empty() && e.c.head() == [lm]),
            "dl_root::flush must seed owl:Thing consequence M({aux}) into the root store"
        );
    }

    #[test]
    fn root_st_bytes_poll_ticks_across_nested_tables_and_matches_bytes() {
        let mut root = RootSt::default();
        let entries = 200u32;
        for i in 0..entries {
            root.by_const.insert(i, vec![(i, Lit::x(i))]);
            root.roles_of.insert(i, vec![i]);
            root.edges.insert(i, vec![i]);
            root.ready.insert(i, vec![i]);
            root.by_succ.insert(i, vec![(i, i)]);
            root.pred_pending.insert(i, vec![i]);
        }

        let mut ticks = 0usize;
        let polled = root
            .bytes_poll(&mut |w| {
                ticks += w;
                Ok::<(), ()>(())
            })
            .expect("RootSt::bytes_poll must succeed");
        assert_eq!(polled, root.bytes());
        assert_eq!(ticks, 6 * entries as usize);

        let mut stop_ticks = 0usize;
        let stopped = root.bytes_poll(&mut |w| {
            stop_ticks += w;
            if stop_ticks >= 512 { Err(()) } else { Ok(()) }
        });
        assert!(stopped.is_err());
        assert_eq!(stop_ticks, 512);
    }

    #[test]
    fn dl_ix_top_univ_build_enforces_peak_budget_stop_and_exact_bytes() {
        use super::super::dl_norm::{Allowed, normalize};
        use super::super::index::{Axioms, Halt, Index, Interner};
        use std::sync::atomic::{AtomicUsize, Ordering};

        // Build an ontology with 600 pure top-universals so temporary `visited` and `top_alls`
        // allocations during construction exceed the completed retained tables by several KiB.
        let mut src = String::from(
            "Prefix(:=<http://ex.org/>) Ontology(
                SubClassOf(:A ObjectUnionOf(:B :C))
                ClassAssertion(:A :i0)\n",
        );
        for i in 0..600 {
            src.push_str(&format!(
                "SubClassOf(owl:Thing ObjectAllValuesFrom(:r{i} :T{i}))\n"
            ));
        }
        src.push(')');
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
                rooted: true,
                ..Allowed::default()
            },
        )
        .unwrap()
        .unwrap();
        ax.dl = Some(Box::new(dl_ax));

        // 1. Unbounded build succeeds and accounts for the three new tables non-vacuously.
        let mut ix = Index::build(&ax, &mut it, None, &|| false).unwrap();
        let dx = ix.dl.as_mut().expect("Tier D index");
        let top_cap = dx.top_pure_univ.capacity() * 4
            + dx.top_emit.capacity() * 4
            + dx.top_alls.capacity() * 8;
        let top_log = dx.top_pure_univ.len() * 4 + dx.top_emit.len() * 4 + dx.top_alls.len() * 8;
        assert!(top_cap > 0 && top_log > 0);
        let polled_with = dx.bytes_poll(&mut |_| Ok::<(), ()>(())).unwrap();
        let logical_with = dx.logical_bytes();
        let saved_pure = std::mem::take(&mut dx.top_pure_univ);
        let saved_emit = std::mem::take(&mut dx.top_emit);
        let saved_alls = std::mem::take(&mut dx.top_alls);
        let polled_without = dx.bytes_poll(&mut |_| Ok::<(), ()>(())).unwrap();
        let logical_without = dx.logical_bytes();
        assert_eq!(polled_with - polled_without, top_cap);
        assert_eq!(logical_with - logical_without, top_log);
        dx.top_pure_univ = saved_pure;
        dx.top_emit = saved_emit;
        dx.top_alls = saved_alls;

        // 2. Cap strictly above completed retained bytes, but below construction peak (which
        // holds `visited` beside the three tables), must fail with `Halt::Memory` under both
        // direct `PairBudget` and `numeric::Budget` (`ScratchGuard`).
        let retained_total = it.core_bytes() + ax.bytes() + ix.bytes();
        let tight_cap = retained_total + 128;
        let err = Index::build(&ax, &mut it, Some(tight_cap), &|| false);
        assert!(
            matches!(err, Err(Halt::Memory(_))),
            "expected construction peak above retained cap to halt on memory, got {}",
            if err.is_ok() { "Ok" } else { "Stopped" }
        );
        let budget_cap = it.bytes() + ax.bytes() + ix.bytes() + 128;
        let budget = super::super::numeric::Budget::new(
            &super::super::Limits {
                max_memory: Some(budget_cap),
                ..super::super::Limits::default()
            },
            0,
            None,
        );
        budget.baseline(it.bytes() + ax.bytes()).unwrap();
        it.ranges.budget = Some(budget);
        let err_budget = Index::build(&ax, &mut it, Some(budget_cap), &|| false);
        it.ranges.budget = None;
        assert!(
            matches!(err_budget, Err(Halt::Memory(_))),
            "expected ScratchGuard peak above retained cap to halt on memory"
        );

        // 3. Cancellation predicate returning true mid-traversal (after the initial entry check)
        // must halt pure-top-universal construction with `Halt::Stopped`.
        let polls = AtomicUsize::new(0);
        let stop = || polls.fetch_add(1, Ordering::Relaxed) >= 2;
        let stopped = Index::build(&ax, &mut it, None, &stop);
        assert!(
            matches!(stopped, Err(Halt::Stopped)),
            "expected stop predicate to halt top-universal construction mid-traversal"
        );
        assert!(
            polls.load(Ordering::Relaxed) >= 3,
            "expected multiple polls through traversal, got {}",
            polls.load(Ordering::Relaxed)
        );
    }

    #[test]
    fn dl_ix_top_univ_build_polls_leaf_dequeue_final_sort_and_pre_return() {
        use super::super::dl_norm::{Allowed, normalize};
        use super::super::index::{Axioms, Halt, Index, Interner};
        use std::sync::atomic::{AtomicUsize, Ordering};

        // 600 leaf pure top-universals (each with an empty `told_of` row) produce 600 entries
        // in `pure_univ` and 600 pairs in `top_alls` with no irreflexive roles.
        // Leaf dequeue, polled sorting/dedup, and the final pre-return stop check must all
        // poll cooperatively and halt with `Halt::Stopped` without committing retained bytes.
        let mut src = String::from(
            "Prefix(:=<http://ex.org/>) Ontology(
                SubClassOf(:A ObjectUnionOf(:B :C))
                ClassAssertion(:A :i0)\n",
        );
        for i in 0..600 {
            src.push_str(&format!(
                "SubClassOf(owl:Thing ObjectAllValuesFrom(:r{i} :T{i}))\n"
            ));
        }
        src.push(')');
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
                rooted: true,
                ..Allowed::default()
            },
        )
        .unwrap()
        .unwrap();
        ax.dl = Some(Box::new(dl_ax));

        // 1. Count total `stop()` polls across the full build.
        // Without polling leaf dequeue (~5 polls), `pure_univ` sort (~7 polls), `top_alls`
        // sort+dedup (~12 polls), and final pre-return check (1 poll), total polls stay ~15.
        // With all phases polled, total polls exceed 30.
        let total = AtomicUsize::new(0);
        let count_stop = || {
            total.fetch_add(1, Ordering::Relaxed);
            false
        };
        let ix = Index::build(&ax, &mut it, None, &count_stop).unwrap();
        let total_polls = total.load(Ordering::Relaxed);
        assert_eq!(dix(&ix).top_alls.len(), 600);
        assert!(
            total_polls >= 30,
            "expected leaf dequeue, sorts/dedup, and pre-return checks to poll (got {total_polls})"
        );

        // 2. Stopping inside final pair ordering/dedup (`total_polls - 3`) and on the very
        // last pre-return poll (`total_polls`) must both return `Halt::Stopped` and leave
        // the numeric budget's retained bytes uncommitted.
        for stop_at in [total_polls - 3, total_polls] {
            let budget = super::super::numeric::Budget::new(
                &super::super::Limits {
                    max_memory: Some(128 * 1024 * 1024),
                    ..super::super::Limits::default()
                },
                0,
                None,
            );
            let base = it.bytes() + ax.bytes();
            budget.baseline(base).unwrap();
            let used_before = budget.retained_storage();
            it.ranges.budget = Some(budget);
            let seen = AtomicUsize::new(0);
            let stop = || seen.fetch_add(1, Ordering::Relaxed) + 1 >= stop_at;
            let res = Index::build(&ax, &mut it, Some(128 * 1024 * 1024), &stop);
            let used_after = it.ranges.budget.as_ref().unwrap().retained_storage();
            it.ranges.budget = None;
            assert!(
                matches!(res, Err(Halt::Stopped)),
                "stop_at={stop_at} (total={total_polls}): expected Halt::Stopped"
            );
            assert_eq!(
                used_after, used_before,
                "stop_at={stop_at}: stopped build must not commit retained bytes"
            );
        }
    }

    /// Rooted Tier D `on_role` bills/polls every clause maximum in `x.store.maxima(i)` before
    /// filtering, so a single clause with many non-matching maximal literals still stops promptly.
    #[test]
    fn rooted_rdis_bills_each_clause_maximum_before_filtering() {
        use crate::classify::dl_norm::DlAx;
        use crate::classify::dl_rules::METER_CHECK;
        use crate::classify::index::{Axioms, Interner, RoleName, role_disjoint_pair};
        use crate::model::{Class, NamedIndividual, ObjectProperty};
        use std::cell::Cell;

        let mut it = Interner::new();
        let _a_ex = it.nominal(&NamedIndividual::new("urn:root_rdis:a"));
        let _b_ex = it.nominal(&NamedIndividual::new("urn:root_rdis:b"));
        let a = 0u32;
        let b = 1u32;
        let r = it.role(RoleName::Object(ObjectProperty::new("urn:root_rdis:r")));
        let s = it.role(RoleName::Object(ObjectProperty::new("urn:root_rdis:s")));
        let mut ax = Axioms::default();
        let mut dl_ax = DlAx {
            root: Some(TOP),
            ..Default::default()
        };
        dl_ax.rdis.push(role_disjoint_pair(r, s));
        ax.dl = Some(Box::new(dl_ax));
        let ix = Index::build(&ax, &mut it, None, &|| false).unwrap();

        let mut st = State::default();
        let run = DlRun::default();
        let inv = inv_of(&ix, dix(&ix));
        let u = a;
        let mut head = Vec::new();
        // Add > METER_CHECK * 4 non-matching maximal literals on constant `u` to a single
        // live clause so the outer `roles_of` loop only ticks once while `maxima(i)` has many items.
        let n_max = METER_CHECK * 4 + 16;
        for k in 0..n_max {
            let ck = it.class(&Class::new(format!("urn:root_rdis:c{k}")));
            let Made::Lit(lit) = run.lits.lit(XLit::Atom(ck, RTerm::C(u)), inv) else {
                panic!("expected literal");
            };
            head.push(lit);
        }
        let x = ds(&mut st);
        assert!(x.store.add(Clause::new(vec![], head)).is_some());
        let cid = (x.store.clauses.len() - 1) as u32;
        let order = Rooted {
            ix: &ix,
            lits: &run.lits,
            inv: &inv,
            ground_total: false,
            total_named: false,
        };
        let mut max = Vec::new();
        assert_eq!(x.store.next(&ix, Some(&order), &mut max), Some(cid));
        assert_eq!(x.store.maxima(cid).len(), n_max);
        x.root
            .get_or_insert_with(Box::default)
            .roles_of
            .entry(u)
            .or_default()
            .push(cid);

        struct StopOnCheck {
            run: DlRun,
            checks: Cell<usize>,
        }
        impl Sink for StopOnCheck {
            fn me(&mut self, _: Concl) {}
            fn send(&mut self, _: Ex, _: Concl) {}
            fn dl(&self) -> &DlRun {
                &self.run
            }
            fn go_on(&self) -> bool {
                self.checks.set(self.checks.get() + 1);
                false
            }
        }
        let mut sink = StopOnCheck {
            run,
            checks: Cell::new(0),
        };
        let mut guard = Guard::new(&mut sink);
        let prem = (vec![], vec![]);
        let mut found = Found::default();
        let ok = on_role(
            &ix,
            &st,
            &mut guard,
            r,
            u,
            RTerm::C(b),
            &prem,
            &mut found,
            false,
        );
        drop(guard);
        assert!(
            !ok,
            "rooted rdis scan must bill each clause maximum before filtering and stop cleanly"
        );
        assert!(
            sink.checks.get() >= 1,
            "rooted rdis maxima scan must invoke go_on()"
        );
    }
}
