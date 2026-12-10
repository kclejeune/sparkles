//! The Horn normalization of roadmap item 603's Tier H: the axioms outside OWL 2 EL whose
//! clauses have at most one disjunct, turned into the forms that the rules of Kazakov's
//! consequence-driven calculus for Horn-SHIQ read (*Consequence-Driven Reasoning for Horn
//! SHIQ Ontologies*, IJCAI 2009, Table 3).
//!
//! A class expression in a positive position becomes an expression `x` with `x ⊑ E`, and
//! one in a negative position an expression `y` with `E ⊑ y`, by the polarity rules of the
//! structural transformation, with fresh classes for what the index cannot read in place.
//! The forms are those of the EL index with three more nodes: `∀R.A` and `≤1 S.B` in
//! positive positions and the fresh classes. A positive `≥n S.C`, n ≥ 2, becomes two
//! existential restrictions to fresh, disjoint subclasses of C, as the paper's Lemma 2
//! does for `≥2 S.C`, so that the at-most rule merges them only to find the merge
//! unsatisfiable. No Horn axiom tells two distinct successors from more. A
//! negation, a universal or a number restriction on the left side moves to the right side
//! as its dual, which keeps an axiom such as `DisjointClasses(¬A B)` Horn.
//!
//! Roles have inverses, and the role hierarchy is closed under them. A universal
//! restriction on a role that a chain or transitivity reaches is unfolded by the automaton
//! of the role (Horrocks, Kutz and Sattler, *The Even More Irresistible SROIQ*, KR 2006), a
//! fresh class per state, so that the rules propagate universals only along the links that
//! existential restrictions create. The automaton can be exponential in the depth of the
//! role hierarchy, and a run whose automata pass [`MAX_STATES`] states, or whose role
//! inclusions are not regular, takes no axiom outside OWL 2 EL.
//!
//! An axiom the normalization cannot take, because it is not Horn, names an individual,
//! the top or bottom property or a datatype outside OWL 2 EL, or breaks the restriction to
//! simple roles, stays left out and reported, which is sound.

use super::index::{
    Axioms, BOTTOM, Ex, Halt, Interner, NO_ROLE, Node, POLL_WORK, Role, RoleName, Roles, Scope,
    TOP, class_expression,
};
use crate::model::*;
use crate::vocab;
use rustc_hash::{FxHashMap, FxHashSet};
use std::collections::BTreeSet;

/// The most states the automata of a run may have together.
pub const MAX_STATES: usize = 1 << 16;

/// The most classes of a node's told closure with which a run defers the node's states.
const DEFER_CLOSURE: usize = 64;
/// The distinct successors that the normalization makes for a minimum cardinality of two
/// or more. The Horn rules hold no at-most restriction above one in a positive position
/// and no minimum above one in a negative one, so nothing they take tells two distinct
/// successors from more.
pub const AT_LEAST_WITNESSES: u32 = 2;

/// What the Horn normalization adds to the normalized axioms.
#[derive(Default)]
pub struct HornAx {
    /// pairs of roles that cannot link one pair of elements together
    pub clash: Vec<(Role, Role)>,
    /// the fillers of at-most restrictions, which the index reads as premises
    pub premises: Vec<Ex>,
    /// the automaton of each role that a chain or transitivity reaches
    pub autos: FxHashMap<Role, Nfa>,
    /// the axioms outside OWL 2 EL the run takes
    pub taken: usize,
    /// the ranges of roles that chains reach whose universal on `owl:Thing` the run
    /// leaves out, since the ranges of the links that end their paths give it
    /// ([`ends_in_range`])
    pub ranges_covered: usize,
}

impl HornAx {
    pub fn bytes_poll<E>(&self, tick: &mut impl FnMut(usize) -> Result<(), E>) -> Result<usize, E> {
        let mut total = self.clash.capacity() * 8 + self.premises.capacity() * 4;
        for a in self.autos.values() {
            tick(1)?;
            total += 64 + a.trans.capacity() * 16;
        }
        Ok(total)
    }

    pub fn logical_bytes(&self) -> usize {
        self.clash.len() * 8
            + self.premises.len() * 4
            + self
                .autos
                .values()
                .map(|a| 64 + a.trans.len() * 16)
                .sum::<usize>()
    }
}

/// What the Horn rules read in the index.
pub struct HornIx {
    /// for each expression, [`HornIx::FILLER`] and [`HornIx::UNFOLDED`]
    pub flags: Vec<u8>,
    /// the first id of the contexts the saturation creates for conjunctions
    pub base: Ex,
    /// whether the rules pass over a successor that another dominates, which a run
    /// without individuals, universal roles or functional data roles does (item 710)
    pub dominate: bool,
    /// the roles whose transitions the automata lost because no link or loop of the run
    /// can meet a universal on them ([`EpsFree::prune`]), sorted. The rules check in
    /// debug builds that no link or loop does.
    pub dead: Vec<Role>,
    /// for each role, whether no at-most restriction counts a predecessor linked by it,
    /// since the role has no inverse or its inverse is under the role of no at-most
    /// restriction of the index. R7 reads that a predecessor is real only for a
    /// predecessor that a restriction counts, so a context with an instance does not tell
    /// a successor linked by such a role (roadmap item 1025). A role past the end of the
    /// table counts as one that a restriction may count. R7 keeps that a predecessor is
    /// real by the predecessor alone, and a link that a chain composes carries no
    /// realness, so the table is empty, and every role counts, when the result of a
    /// composition is a role that a restriction counts.
    pub uncounted: Vec<bool>,
    /// at-most restrictions `≤1 S.B` that `owl:Thing` holds directly (and that appear as
    /// no premise in the index), sorted and deduplicated. Reading them from the index
    /// spares every context a copy of the restriction in its subsumers, its Horn state
    /// and its pending merges (roadmap item 1620).
    pub top_atmost: Vec<(Role, Ex)>,
    /// what a run that defers the states of the automata reads, which only the run that
    /// starts again after the Horn rules passed their memory budget builds
    /// ([`defer_states`])
    pub defer: Option<Box<Defer>>,
}

/// A state of an automaton that a run defers (F24, "Deferred states of the Horn rules"):
/// a fresh class of the unfolding of a negative existential restriction `∃t.Z ⊑ G`, or
/// the node `∃t.Z` itself where a final state that no transition leaves stands for it.
#[derive(Clone, Copy)]
pub struct DeferState {
    /// the roles of the transitions of the state's unfolding, as their place in
    /// [`Defer::keys`]
    pub key: u32,
    /// the unfolding's id (0..unfoldings), so `deferred` can tell whether two states
    /// belong to distinct conflicting unfoldings
    pub group: u32,
    /// where the tokens that make the state needed start and end in [`Defer::needs`]
    pub need: (u32, u32),
    /// where the conflict tags shared with other deferred unfoldings start and end in
    /// [`Defer::conflict_tags`]
    pub tags: (u32, u32),
}

/// What the unfoldings of one shape share: the roles of their transitions between states,
/// and the roles along which a link or loop can turn a state into a different state.
struct DeferKey {
    /// the roles of the transitions between the states, sorted
    labels: Vec<Role>,
    /// for each role, whether it is under one of `labels`
    pass: Vec<bool>,
    /// whether any link or loop can turn a state of this key into a different state
    has_zig: bool,
}

/// The tables of a run that defers the states of the automata. R3 leaves a state out of
/// the conjunction of a successor that cannot use it. A context publishes what makes a
/// state of use to it as tokens, each a key with an expression:
/// - UP-need tokens (bits 63..62 clear) flow backward along R3 (`pass[r]`), never forward.
/// - ZIG markers (bit 62 set) mark contexts that can bounce a state into a different state
///   and flow backward along reversible roles (`pass[r] && pass[inv(r)]`).
/// - DOWN-need tokens (bit 63 set) flow forward along R4 (`pass[inv(r)]`) into zig-capable
///   successors only, and never flow backward to another predecessor.
pub struct Defer {
    /// for each expression, one more than the place in `states` of the state it is, or 0
    state: Vec<u32>,
    states: Vec<DeferState>,
    /// for each expression, where its tokens start in `watch`, with the end past the last
    watch_at: Vec<u32>,
    /// the UP-need tokens that each expression publishes
    watch: Vec<u64>,
    /// for each unfolding, the UP-need tokens of which the profile of a context that needs
    /// its states holds one, beside the token of `owl:Thing`
    needs: Vec<u64>,
    /// conflict tags (conjunction or disjointness group ids) shared between deferred
    /// unfoldings, so `deferred` keeps both when a single link offers both
    conflict_tags: Vec<u32>,
    keys: Vec<DeferKey>,
    /// for each role, the keys whose states a link by the role turns into a different state
    zig_keys: Vec<Vec<u32>>,
    /// for each role, the keys whose states a loop by the role turns into a different state
    loop_zig_keys: Vec<Vec<u32>>,
    /// for each role, the `exist_token(key, s)` tokens triggered directly when a link by
    /// the role creates a successor (either `r ⊑ s` or `r` right-composes into `s`)
    link_exist: Vec<Vec<u64>>,
    /// for each role, the UP `exist_token(key, s)` tokens published on the source of a
    /// successor link by the role (subset of `link_exist` where `passes(key, r)`)
    succ_exist: Vec<Vec<u64>>,
    /// for each role, the UP `exist_token(key, s)` tokens published on a context with a
    /// loop by the role
    loop_exist: Vec<Vec<u64>>,
    /// for each role, the DOWN `exist_token(key, s)` tokens published on the target of a
    /// backward link by the role (for zig-capable keys only)
    back_exist: Vec<Vec<u64>>,
    /// for each role, whether a link by it can leave a state out
    carry: Vec<bool>,
    /// for each role, whether the source of a link by it reads the profile of the link's
    /// target (to re-flush deferred states or pull UP-need / ZIG tokens backward)
    read_succ: Vec<bool>,
    /// for each role, whether a zig-capable target of a link by it pulls DOWN-need tokens
    /// forward from the link's source
    read_pred: Vec<bool>,
}

/// Bit 63 marks a DOWN-need token (flows forward into zig-capable successors only, never
/// backward to another predecessor).
pub const DOWN_BIT: u64 = 1u64 << 63;
/// Bit 62 marks a ZIG-capable marker token `zig_token(key)`.
pub const ZIG_BIT: u64 = 1u64 << 62;
/// Bit 61 marks an existential-trigger (`exist_of`) role token `exist_token(key, role)`.
const EXIST_BIT: u64 = 1u64 << 61;
/// Bit 60 marks a multi-member disjointness-set token `disj_token(key, id)`.
const DISJ_BIT: u64 = 1u64 << 60;
const KEY_MASK: u64 = !(DOWN_BIT | ZIG_BIT | EXIST_BIT | DISJ_BIT);

/// The UP-need token of an expression that the states of `key` wait for.
#[inline]
pub fn token(key: u32, y: Ex) -> u64 {
    (key as u64) << 32 | y as u64
}

/// The ZIG-capable marker token for `key`.
#[inline]
pub fn zig_token(key: u32) -> u64 {
    ZIG_BIT | ((key as u64) << 32)
}

/// The UP-need token for an `exist_of` trigger role `s` needed by states of `key`.
#[inline]
fn exist_token(key: u32, s: Role) -> u64 {
    EXIST_BIT | ((key as u64) << 32) | s as u64
}

/// The UP-need token for a multi-member disjointness set (excluding the waiting node's
/// own member so a node never wakes itself).
#[inline]
fn disj_token(key: u32, id: u32) -> u64 {
    DISJ_BIT | ((key as u64) << 32) | id as u64
}

/// Whether `t` is a DOWN-need token.
#[inline]
pub fn is_down(t: u64) -> bool {
    t & DOWN_BIT != 0
}

/// Whether `t` is a ZIG marker token.
#[inline]
pub fn is_zig(t: u64) -> bool {
    t & ZIG_BIT != 0
}

/// The key of any token (UP-need, DOWN-need, or ZIG marker).
#[inline]
pub fn token_key(t: u64) -> u32 {
    ((t & KEY_MASK) >> 32) as u32
}

impl Defer {
    /// The state that the expression is, when a run defers it.
    #[inline]
    pub fn state(&self, e: Ex) -> Option<DeferState> {
        match self.state.get(e as usize).copied().unwrap_or(0) {
            0 => None,
            at => Some(self.states[at as usize - 1]),
        }
    }

    /// The tokens that a context publishes when it holds the expression.
    #[inline]
    pub fn watch(&self, e: Ex) -> &[u64] {
        let at = e as usize;
        match (self.watch_at.get(at), self.watch_at.get(at + 1)) {
            (Some(&a), Some(&b)) => &self.watch[a as usize..b as usize],
            _ => &[],
        }
    }

    /// The number of states the run defers.
    #[cfg(test)]
    pub fn states(&self) -> usize {
        self.states.len()
    }

    /// The number of keys.
    #[inline]
    pub fn keys(&self) -> u32 {
        self.keys.len() as u32
    }

    /// Whether `r` is under the role of a transition of the states of `key`, so that such
    /// a state passes a link by `r`.
    #[inline]
    pub fn passes(&self, key: u32, r: Role) -> bool {
        self.keys
            .get(key as usize)
            .and_then(|k| k.pass.get(r as usize))
            .copied()
            .unwrap_or(false)
    }

    /// The keys whose states a link by `r` turns into a different state.
    #[inline]
    pub fn turns(&self, r: Role) -> &[u32] {
        self.zig_keys.get(r as usize).map_or(&[], Vec::as_slice)
    }

    /// The keys whose states a loop by `r` turns into a different state.
    #[inline]
    pub fn loop_turns(&self, r: Role) -> &[u32] {
        self.loop_zig_keys
            .get(r as usize)
            .map_or(&[], Vec::as_slice)
    }

    /// The `exist_of` tokens triggered directly when a link by `r` creates a successor.
    #[inline]
    pub fn link_exist(&self, r: Role) -> &[u64] {
        self.link_exist.get(r as usize).map_or(&[], Vec::as_slice)
    }

    /// The UP `exist_of` tokens published on the source of a link by `r`.
    #[inline]
    pub fn succ_exist(&self, r: Role) -> &[u64] {
        self.succ_exist.get(r as usize).map_or(&[], Vec::as_slice)
    }

    /// The UP `exist_of` tokens published on a context with a loop by `r`.
    #[inline]
    pub fn loop_exist(&self, r: Role) -> &[u64] {
        self.loop_exist.get(r as usize).map_or(&[], Vec::as_slice)
    }

    /// The DOWN `exist_of` tokens published on the target of a backward link by `r`.
    #[inline]
    pub fn back_exist(&self, r: Role) -> &[u64] {
        self.back_exist.get(r as usize).map_or(&[], Vec::as_slice)
    }

    /// Whether key `k` has any zig-capable link or loop.
    #[inline]
    pub fn key_has_zig(&self, key: u32) -> bool {
        self.keys.get(key as usize).is_some_and(|k| k.has_zig)
    }

    /// The conflict tags shared with other deferred unfoldings for `s`.
    #[inline]
    pub fn state_tags(&self, s: DeferState) -> &[u32] {
        let (a, b) = s.tags;
        self.conflict_tags
            .get(a as usize..b as usize)
            .unwrap_or(&[])
    }

    /// Whether a link by `r` can leave a state out of its target's conjunction.
    #[inline]
    pub fn carries(&self, r: Role) -> bool {
        self.carry.get(r as usize).copied().unwrap_or(false)
    }

    /// Whether the source of a link by `r` reads the profile of the link's target.
    #[inline]
    pub fn reads_succ(&self, r: Role) -> bool {
        self.read_succ.get(r as usize).copied().unwrap_or(false)
    }

    /// Whether a zig-capable target of a link by `r` reads the profile of the link's source.
    #[inline]
    pub fn reads_pred(&self, r: Role) -> bool {
        self.read_pred.get(r as usize).copied().unwrap_or(false)
    }

    /// Whether a context with the profile `prof` needs the state via an UP-need token:
    /// the profile holds `token(key, TOP)` or an UP-need token in `s.need`.
    pub fn needed(&self, s: DeferState, prof: &[u64]) -> bool {
        if prof.is_empty() {
            return false;
        }
        let has = |t: u64| prof.binary_search(&t).is_ok();
        let (a, b) = s.need;
        has(token(s.key, TOP))
            || self
                .needs
                .get(a as usize..b as usize)
                .is_some_and(|ts| ts.iter().any(|&t| has(t)))
    }

    /// Whether a context with the profile `prof` needs the state via either an UP-need
    /// or a DOWN-need token (used when extending a zig-capable successor that can bounce
    /// a state back to this context).
    pub fn needed_any(&self, s: DeferState, prof: &[u64]) -> bool {
        if prof.is_empty() {
            return false;
        }
        let has = |t: u64| prof.binary_search(&t).is_ok();
        let top = token(s.key, TOP);
        if has(top) || has(DOWN_BIT | top) {
            return true;
        }
        let (a, b) = s.need;
        self.needs
            .get(a as usize..b as usize)
            .is_some_and(|ts| ts.iter().any(|&t| has(t) || has(DOWN_BIT | t)))
    }

    pub fn bytes(&self) -> usize {
        let lists = |v: &Vec<Vec<u32>>| {
            v.capacity() * size_of::<Vec<u32>>() + v.iter().map(|k| k.capacity() * 4).sum::<usize>()
        };
        let lists64 = |v: &Vec<Vec<u64>>| {
            v.capacity() * size_of::<Vec<u64>>() + v.iter().map(|k| k.capacity() * 8).sum::<usize>()
        };
        self.state.capacity() * 4
            + self.states.capacity() * size_of::<DeferState>()
            + self.watch_at.capacity() * 4
            + self.watch.capacity() * 8
            + self.needs.capacity() * 8
            + self.conflict_tags.capacity() * 4
            + self.keys.capacity() * size_of::<DeferKey>()
            + self
                .keys
                .iter()
                .map(|k| k.labels.capacity() * size_of::<Role>() + k.pass.capacity())
                .sum::<usize>()
            + lists(&self.zig_keys)
            + lists(&self.loop_zig_keys)
            + lists64(&self.link_exist)
            + lists64(&self.succ_exist)
            + lists64(&self.loop_exist)
            + lists64(&self.back_exist)
            + self.carry.capacity()
            + self.read_succ.capacity()
            + self.read_pred.capacity()
    }

    pub fn logical_bytes(&self) -> usize {
        let lists = |v: &Vec<Vec<u32>>| {
            v.len() * size_of::<Vec<u32>>() + v.iter().map(|k| k.len() * 4).sum::<usize>()
        };
        let lists64 = |v: &Vec<Vec<u64>>| {
            v.len() * size_of::<Vec<u64>>() + v.iter().map(|k| k.len() * 8).sum::<usize>()
        };
        self.state.len() * 4
            + self.states.len() * size_of::<DeferState>()
            + self.watch_at.len() * 4
            + self.watch.len() * 8
            + self.needs.len() * 8
            + self.conflict_tags.len() * 4
            + self.keys.len() * size_of::<DeferKey>()
            + self
                .keys
                .iter()
                .map(|k| k.labels.len() * size_of::<Role>() + k.pass.len())
                .sum::<usize>()
            + lists(&self.zig_keys)
            + lists(&self.loop_zig_keys)
            + lists64(&self.link_exist)
            + lists64(&self.succ_exist)
            + lists64(&self.loop_exist)
            + lists64(&self.back_exist)
            + self.carry.len()
            + self.read_succ.len()
            + self.read_pred.len()
    }
}

impl HornIx {
    /// The expression is the filler of an at-most restriction, whose holders the
    /// contexts tell their neighbours.
    pub const FILLER: u8 = 1;
    /// The expression is a universal on a role with an automaton, whose told subsumer,
    /// the automaton's first state, stands for it, so that the Horn rules pass over it.
    pub const UNFOLDED: u8 = 2;
    /// The expression adds nothing to a successor that every context does not hold: it is
    /// a class that no rule takes as a premise, whose told subsumers are those of
    /// `owl:Thing` or absorbed classes. R3 passes over a universal with such a filler,
    /// whose successors would send nothing back for it, while R4 still takes the filler
    /// to the predecessors, where it can be a named class's answer.
    pub const ABSORBED: u8 = 4;
    /// The expression is a universal on a universal role, which holds everywhere once a
    /// real context holds it, as a fact of a universal role (F24, "The Horn rules with
    /// individuals"), so that R3 and R4 pass over it.
    pub const GLOBAL: u8 = 8;

    #[inline]
    pub fn is(&self, e: Ex, flag: u8) -> bool {
        self.flags.get(e as usize).is_some_and(|&f| f & flag != 0)
    }

    pub fn bytes(&self) -> usize {
        self.flags.capacity()
            + self.dead.capacity() * size_of::<Role>()
            + self.uncounted.capacity()
            + self.top_atmost.capacity() * size_of::<(Role, Ex)>()
            + self.defer.as_ref().map_or(0, |d| d.bytes())
    }

    pub fn logical_bytes(&self) -> usize {
        self.flags.len()
            + self.dead.len() * size_of::<Role>()
            + self.uncounted.len()
            + self.top_atmost.len() * size_of::<(Role, Ex)>()
            + self.defer.as_ref().map_or(0, |d| d.logical_bytes())
    }

    /// Whether an at-most restriction of the index can count a predecessor linked to its
    /// context by `r`, which [`HornIx::uncounted`] answers.
    #[inline]
    pub fn counts_back(&self, r: Role) -> bool {
        !self.uncounted.get(r as usize).copied().unwrap_or(false)
    }

    /// Whether `r` is under a role whose transitions the automata lost, for the checks
    /// of a debug build. It searches the sorted list for `r` and each role above it, so
    /// that a run with many links and many such roles is not checked by their product.
    pub fn dead_over(&self, roles: &Roles, r: Role) -> bool {
        let dead = |t: Role| self.dead.binary_search(&t).is_ok();
        dead(r)
            || roles
                .sup
                .get(r as usize)
                .is_some_and(|v| v.iter().any(|&t| dead(t)))
    }

    /// Whether `r` is under the inverse of a role whose transitions the automata lost.
    pub fn dead_over_inverse(&self, roles: &Roles, r: Role) -> bool {
        let dead = |i: Role| {
            roles
                .inv(i)
                .is_some_and(|t| self.dead.binary_search(&t).is_ok())
        };
        dead(r)
            || roles
                .sup
                .get(r as usize)
                .is_some_and(|v| v.iter().any(|&i| dead(i)))
    }
}

/// The bytes that [`defer_states`] holds at most for an index of `nodes` expressions and
/// `roles`, beside the lists of the states, the transitions and the watched expressions,
/// which are no longer than the told subsumers and the conjunctions that the index holds
/// already.
pub fn defer_scratch(nodes: usize, roles: &super::index::Roles) -> usize {
    let role_count = roles.sup.len();
    let sup_edges: usize = roles.sup.iter().map(Vec::len).sum();
    let comp_edges: usize = roles.comp.values().map(Vec::len).sum();
    nodes
        .saturating_mul(10 * 4 + 3)
        .saturating_add(role_count.saturating_mul(
            4 + 4 * size_of::<Role>() + 4 * size_of::<Vec<u32>>() + 4 * size_of::<Vec<u64>>(),
        ))
        .saturating_add(
            sup_edges
                .saturating_add(comp_edges)
                .saturating_mul(2 * size_of::<Role>()),
        )
}

/// Builds the tables of a run that defers the states of the automata
/// ([`HornIx::defer`]), or none when `stop` says the run's deadline or cancellation came
/// or the index has no such state. The work is linear in the told subsumers and the
/// conjunctions of the index, and for each unfolding in the pairs of its transitions.
///
/// The unfolding of a negative existential restriction `∃t.Z ⊑ G` gives `Z` universals
/// whose fillers are fresh classes, the states of the automaton, each with universals on
/// further states, and gives the final states the node `∃t.Z`, which is also the filler
/// of the universal of a transition into a final state that no transition leaves. The
/// run defers the states of an unfolding that the index reads in this way only.
///
/// - Each fresh class is in no conjunction, fills no negative existential restriction
///   and no at-most restriction, and is in no set of disjoint classes. Its told
///   subsumers are universals on states of the unfolding, which no automaton unfolds
///   again and whose roles are not universal, and the one node `∃t.Z`.
/// - Every expression outside the unfolding with a told subsumer that is a state, or a
///   universal on a state or on the node, is `Z`, so that an element in a state reaches
///   an element of `Z` along a path that implies `t`, as the automaton's construction
///   gives, and is in `∃t.Z`.
/// - The node has no told subsumer, fills no negative existential restriction and no
///   at-most restriction, is in no set of disjoint classes, and each conjunction it is in
///   has another operand that is no such node and holds none. The node's consequences at
///   a context are then those conjunctions, which the context's other subsumers decide.
pub fn defer_states(ix: &mut super::index::Index, stop: &dyn Fn() -> bool) {
    let Some(h) = ix.horn.as_ref() else { return };
    let n = h.flags.len();
    let mut work = 0usize;
    let mut tick = |w: usize| {
        let before = work;
        work += w;
        before / POLL_WORK != work / POLL_WORK && stop()
    };
    let flag = |e: Ex, f: u8| h.flags.get(e as usize).is_some_and(|&x| x & f != 0);
    let unread = |e: Ex| {
        let hd = ix.head(e);
        ix.exist_of(hd).is_empty() && ix.disjoint_of(hd).is_empty() && !flag(e, HornIx::FILLER)
    };
    const NONE: u32 = u32::MAX;
    // the fresh classes that can be states, each the root of its unfolding at first, and
    // their transitions
    let mut part: Vec<u32> = vec![NONE; n];
    let mut members: Vec<Ex> = Vec::new();
    let mut trans: Vec<(Ex, Role, Ex)> = Vec::new();
    // the existential restriction among each state's told subsumers
    let mut final_of: Vec<Ex> = vec![NONE; n];
    for q in 0..n as Ex {
        let hd = ix.head(q);
        if !matches!(hd.node, Node::Fresh(_)) {
            continue;
        }
        let told = ix.told_of(hd);
        if tick(1 + told.len()) {
            return;
        }
        if told.is_empty() || !ix.conj_of(hd).is_empty() || !unread(q) {
            continue;
        }
        let at = trans.len();
        let mut filler = NONE;
        let mut ok = true;
        for &t in told {
            match ix.head(t).node {
                Node::Forall(l, x) if !flag(t, HornIx::UNFOLDED | HornIx::GLOBAL) => {
                    trans.push((q, l, x))
                }
                Node::Exist(..) if filler == NONE => filler = t,
                _ => ok = false,
            }
        }
        if !ok {
            trans.truncate(at);
            continue;
        }
        part[q as usize] = q;
        final_of[q as usize] = filler;
        members.push(q);
    }
    if members.is_empty() {
        return;
    }
    fn find(part: &mut [u32], mut x: u32) -> u32 {
        while part[x as usize] != x {
            part[x as usize] = part[part[x as usize] as usize];
            x = part[x as usize];
        }
        x
    }
    // a state whose transition leaves the states is in no unfolding the run defers,
    // unless the transition's target is the unfolding's node
    let mut bad: Vec<bool> = vec![false; n];
    for &(q, _, x) in &trans {
        if tick(1) {
            return;
        }
        if part[x as usize] != NONE {
            let (a, b) = (find(&mut part, q), find(&mut part, x));
            if a != b {
                part[a.max(b) as usize] = a.min(b);
            }
        }
    }
    // the node of each unfolding: the existential restriction of its final states and of
    // its transitions that leave the states
    let mut node_of: Vec<Ex> = vec![NONE; n];
    let mut give = |part: &mut [u32], bad: &mut [bool], q: Ex, e: Ex| {
        let root = find(part, q) as usize;
        if !matches!(ix.head(e).node, Node::Exist(..))
            || (node_of[root] != NONE && node_of[root] != e)
        {
            bad[root] = true;
        } else {
            node_of[root] = e;
        }
    };
    for &q in &members {
        if final_of[q as usize] != NONE {
            give(&mut part, &mut bad, q, final_of[q as usize]);
        }
    }
    for &(q, _, x) in &trans {
        if part[x as usize] == NONE {
            give(&mut part, &mut bad, q, x);
        }
    }
    // the unfolding of each node: the states that reach one node are one unfolding, also
    // when no transition joins them, as when the automaton's start has two branches
    let mut owner: FxHashMap<Ex, u32> = FxHashMap::default();
    for &q in &members {
        let root = find(&mut part, q);
        let e = node_of[root as usize];
        if e == NONE {
            bad[root as usize] = true;
            continue;
        }
        match owner.get(&e).copied() {
            Some(other) => {
                let other = find(&mut part, other);
                if other != root {
                    let (to, from) = (root.min(other), root.max(other));
                    part[from as usize] = to;
                    node_of[to as usize] = e;
                    bad[to as usize] |= bad[from as usize];
                    owner.insert(e, to);
                }
            }
            None => {
                owner.insert(e, root);
            }
        }
    }
    // a part that was refused before it joined another refuses the whole
    for &q in &members {
        let (first, root) = (q, find(&mut part, q));
        if bad[first as usize] {
            bad[root as usize] = true;
        }
    }
    for root in owner.values_mut() {
        *root = find(&mut part, *root);
    }
    // `Z ⊑ ∀l.(∃r.Z)` offers the node to an element that `Z` reaches by `l`, which is
    // then an `r`-predecessor of an element of `Z` and in the node already only when the
    // inverse of `l` is under `r`; an axiom of the ontology with another role gives the
    // element a new `r`-successor, which no deferred state may stand for
    let roles = &ix.roles;
    let back_along = |l: Role, r: Role| roles.inv(l).is_some_and(|i| roles.sub(i, r));
    // an existential restriction that a universal gives beside no state is an unfolding
    // of its own, whose root is the node
    for p in 0..n as Ex {
        let told = ix.told_of(ix.head(p));
        if tick(1 + told.len()) {
            return;
        }
        for &t in told {
            if let Node::Forall(l, x) = ix.head(t).node
                && !flag(t, HornIx::UNFOLDED | HornIx::GLOBAL)
                && part[x as usize] == NONE
                && part[p as usize] == NONE
                && matches!(ix.head(x).node, Node::Exist(r, z) if z == p && back_along(l, r))
                && !owner.contains_key(&x)
            {
                owner.insert(x, x);
                node_of[x as usize] = x;
            }
        }
    }
    // the node's own conditions and its told closure, the classes that a context holds
    // with the node. A class of the closure has no consequence beside its conjunctions, its
    // disjointness and the closure's other classes, so that a context that lacks it with
    // the node's states loses only what the profiles watch. A told subsumer that is the
    // node again, as `X ≡ ∃t.Z` gives, is no other consequence.
    let fills_universal: FxHashSet<Ex> = ix.universal.iter().flat_map(|&(a, b)| [a, b]).collect();
    let keyed: FxHashSet<Ex> = ix.keys.iter().map(|k| k.class).collect();
    let quiet =
        |x: Ex| !flag(x, HornIx::FILLER) && !fills_universal.contains(&x) && !keyed.contains(&x);
    let mut closure: FxHashMap<Ex, Vec<Ex>> = FxHashMap::default();
    for (&e, &root) in &owner {
        if tick(1) {
            return;
        }
        if !quiet(e) {
            bad[root as usize] = true;
            continue;
        }
        let mut seen: Vec<Ex> = Vec::new();
        let mut stack: Vec<Ex> = ix.told_of(ix.head(e)).to_vec();
        let mut ok = true;
        while let Some(x) = stack.pop() {
            if x == e || x == TOP || seen.contains(&x) {
                continue;
            }
            seen.push(x);
            let hd = ix.head(x);
            if seen.len() > DEFER_CLOSURE || !matches!(hd.node, Node::Class(_)) || !quiet(x) {
                ok = false;
                break;
            }
            let told = ix.told_of(hd);
            if tick(1 + told.len()) {
                return;
            }
            stack.extend_from_slice(told);
        }
        if ok {
            closure.insert(e, seen);
        } else {
            bad[root as usize] = true;
        }
    }
    // every other holder of a state, or of a universal on a state or on the node, is the
    // filler of the node's restriction
    let filler_of = |e: Ex| match ix.head(e).node {
        Node::Exist(_, z) => z,
        _ => NONE,
    };
    for p in 0..n as Ex {
        let told = ix.told_of(ix.head(p));
        if tick(1 + told.len()) {
            return;
        }
        let mine = if part[p as usize] != NONE {
            find(&mut part, p)
        } else {
            NONE
        };
        for &t in told {
            let root = match ix.head(t).node {
                _ if part[t as usize] != NONE => find(&mut part, t),
                Node::Forall(_, x) if part[x as usize] != NONE => find(&mut part, x),
                Node::Forall(l, x) => match owner.get(&x) {
                    Some(&root) if root != mine => {
                        if !matches!(ix.head(x).node, Node::Exist(r, _) if back_along(l, r)) {
                            bad[root as usize] = true;
                        }
                        root
                    }
                    Some(&root) => root,
                    None => continue,
                },
                _ => continue,
            };
            if root == mine {
                continue;
            }
            let e = node_of[root as usize];
            let unfolded = !flag(t, HornIx::UNFOLDED | HornIx::GLOBAL);
            if e == NONE || filler_of(e) != p || !unfolded {
                bad[root as usize] = true;
            }
        }
    }
    // the partners of each node: the operands beside the node or a class of its closure
    // in a conjunction, and the disjointness sets that they are in. A partner or a set
    // member that is the node or in its closure refuses the node, since only the node's
    // states would give a context what the profile watches. Two nodes conflict when one's
    // closure holds a conjunction operand (or atom inside a nested conjunction) needed by
    // the other, or when their closures hold two distinct members of one disjointness set.
    // Small disjointness groups (<= MAX_CONFLICT_GROUP nodes) defer both sides: each side's
    // states and filler publish an UP-need token waking the other from predecessors (Case
    // B), and both share a conflict tag so `deferred` keeps both when one link offers both
    // (Case C). Conjunction conflicts and larger disjointness cliques are resolved by a
    // linear-time hyperedge greedy independent-set pass ordered by states / (degree + 1),
    // keeping hub conjunction operands eager instead of flooding UP-need tokens across
    // consistent conjunction partners.
    const MAX_CONFLICT_GROUP: usize = 8;
    const MAX_CONFLICT_DEG: usize = 32;
    type NodePartners = (Vec<Ex>, Vec<Ex>, Vec<(u32, Ex)>);
    let mut partners: FxHashMap<Ex, NodePartners> = FxHashMap::default();
    for (&e, clo) in &closure {
        let root = owner[&e] as usize;
        if bad[root] {
            continue;
        }
        if tick(1 + clo.len()) {
            return;
        }
        let own = |x: Ex| x == e || clo.contains(&x);
        let mut conj: Vec<Ex> = Vec::new();
        let mut atoms: Vec<Ex> = Vec::new();
        let mut disj: Vec<(u32, Ex)> = Vec::new();
        let mut ok = true;
        'all: for &y in std::iter::once(&e).chain(clo) {
            let hd = ix.head(y);
            let conjs = ix.conj_of(hd);
            if tick(1 + conjs.len()) {
                return;
            }
            for &(p, _) in conjs {
                let mut stack = vec![p];
                let mut steps = 0usize;
                while let Some(x) = stack.pop() {
                    steps += 1;
                    if steps > 64 || own(x) {
                        ok = false;
                        break 'all;
                    }
                    atoms.push(x);
                    if let Node::Conj(a, b) = ix.head(x).node {
                        stack.push(a);
                        stack.push(b);
                    }
                }
                if tick(steps) {
                    return;
                }
                conj.push(p);
            }
            let dsets = ix.disjoint_of(hd);
            if tick(dsets.len()) {
                return;
            }
            for &set in dsets {
                disj.push((set, y));
            }
        }
        if ok {
            conj.sort_unstable();
            conj.dedup();
            atoms.sort_unstable();
            atoms.dedup();
            disj.sort_unstable();
            disj.dedup();
            if disj.windows(2).any(|w| w[0].0 == w[1].0) {
                bad[root] = true;
            } else {
                partners.insert(e, (conj, atoms, disj));
            }
        } else {
            bad[root] = true;
        }
    }
    let mut peer_of: FxHashMap<Ex, Vec<Ex>> = FxHashMap::default();
    let mut node_tags: FxHashMap<Ex, Vec<u32>> = FxHashMap::default();
    if !partners.is_empty() {
        let mut clo_occ: FxHashMap<Ex, usize> = FxHashMap::default();
        let mut atom_occ: FxHashMap<Ex, usize> = FxHashMap::default();
        let mut set_nodes: FxHashMap<u32, Vec<(Ex, Ex)>> = FxHashMap::default();
        for (&e, (_, atoms, disj)) in &partners {
            let clo = &closure[&e];
            if tick(1 + clo.len() + atoms.len() + disj.len()) {
                return;
            }
            for &x in std::iter::once(&e).chain(clo) {
                *clo_occ.entry(x).or_default() += 1;
            }
            for &x in atoms {
                *atom_occ.entry(x).or_default() += 1;
            }
            for &(set, y) in disj {
                set_nodes.entry(set).or_default().push((e, y));
            }
        }
        let mut heavy_sets: FxHashSet<u32> = FxHashSet::default();
        let mut conflict_pairs: Vec<(Ex, Ex)> = Vec::new();
        for (&set, list) in &set_nodes {
            if tick(1 + list.len()) {
                return;
            }
            if list.len() <= 1 {
                continue;
            }
            if list.len() > MAX_CONFLICT_GROUP {
                let first_y = list[0].1;
                if list.iter().any(|&(_, y)| y != first_y) {
                    heavy_sets.insert(set);
                }
                continue;
            }
            for i in 0..list.len() {
                for j in (i + 1)..list.len() {
                    let (ei, yi) = list[i];
                    let (ej, yj) = list[j];
                    if yi != yj && ei != ej {
                        conflict_pairs.push((ei.min(ej), ei.max(ej)));
                    }
                }
            }
        }
        conflict_pairs.sort_unstable();
        conflict_pairs.dedup();
        for (idx, &(a, b)) in conflict_pairs.iter().enumerate() {
            if tick(1) {
                return;
            }
            peer_of.entry(a).or_default().push(b);
            peer_of.entry(b).or_default().push(a);
            let tag = idx as u32;
            node_tags.entry(a).or_default().push(tag);
            node_tags.entry(b).or_default().push(tag);
        }
        for (&e, peers) in &peer_of {
            if peers.len() > MAX_CONFLICT_DEG {
                bad[owner[&e] as usize] = true;
            }
        }
        let mut has_conj_conflict = false;
        for x in atom_occ.keys() {
            if tick(1) {
                return;
            }
            if clo_occ.contains_key(x) {
                has_conj_conflict = true;
                break;
            }
        }
        if has_conj_conflict || !heavy_sets.is_empty() {
            let mut size: FxHashMap<u32, usize> = FxHashMap::default();
            for &q in &members {
                if tick(1) {
                    return;
                }
                *size.entry(find(&mut part, q)).or_default() += 1;
            }
            let mut order: Vec<(usize, usize, Ex)> = Vec::with_capacity(partners.len());
            for (&e, (_, atoms, disj)) in &partners {
                let clo = &closure[&e];
                if tick(1 + clo.len() + atoms.len() + disj.len()) {
                    return;
                }
                if !bad[owner[&e] as usize] {
                    let w = size.get(&owner[&e]).copied().unwrap_or(0) + 1;
                    let mut deg = 0usize;
                    for &x in atoms {
                        deg += clo_occ.get(&x).copied().unwrap_or(0);
                    }
                    for &x in std::iter::once(&e).chain(clo) {
                        deg += atom_occ.get(&x).copied().unwrap_or(0);
                    }
                    for &(set, _) in disj {
                        if heavy_sets.contains(&set) {
                            deg += set_nodes.get(&set).map_or(0, Vec::len);
                        }
                    }
                    order.push((w, deg, e));
                }
            }
            // GWMIN ordering: largest `w / (deg + 1)` first, breaking ties by `w` then `e`
            order.sort_unstable_by(|&(wa, da, ea), &(wb, db, eb)| {
                let lhs = (wb as u128) * ((da as u128) + 1);
                let rhs = (wa as u128) * ((db as u128) + 1);
                lhs.cmp(&rhs)
                    .then_with(|| wb.cmp(&wa))
                    .then_with(|| eb.cmp(&ea))
            });
            let mut withheld = vec![false; n];
            let mut required = vec![false; n];
            let mut set_owner: FxHashMap<u32, Ex> = FxHashMap::default();
            for (_, _, e) in order {
                let root = owner[&e] as usize;
                if bad[root] {
                    continue;
                }
                let clo = &closure[&e];
                let (_, atoms, disj) = &partners[&e];
                if tick(1 + clo.len() + atoms.len() + disj.len()) {
                    return;
                }
                let conflict = atoms.iter().any(|&x| withheld[x as usize])
                    || std::iter::once(&e)
                        .chain(clo)
                        .any(|&x| required[x as usize])
                    || disj.iter().any(|&(set, y)| {
                        heavy_sets.contains(&set)
                            && set_owner.get(&set).is_some_and(|&prev| prev != y)
                    });
                if conflict {
                    bad[root] = true;
                } else {
                    for &x in std::iter::once(&e).chain(clo) {
                        withheld[x as usize] = true;
                    }
                    for &x in atoms {
                        required[x as usize] = true;
                    }
                    for &(set, y) in disj {
                        if heavy_sets.contains(&set) {
                            set_owner.insert(set, y);
                        }
                    }
                }
            }
        }
    }
    let mut set_members: FxHashMap<u32, Vec<Ex>> = FxHashMap::default();
    for (&e, (_, _, disj)) in &partners {
        if bad[owner[&e] as usize] {
            continue;
        }
        if tick(1 + disj.len()) {
            return;
        }
        for &(set, _) in disj {
            set_members.entry(set).or_default();
        }
    }
    if !set_members.is_empty() {
        for x in 0..n as Ex {
            let sets = ix.disjoint_of(ix.head(x));
            if tick(1 + sets.len()) {
                return;
            }
            for set in sets {
                if let Some(m) = set_members.get_mut(set) {
                    m.push(x);
                }
            }
        }
    }
    // the states the run defers, and the roles of each unfolding's transitions with the
    // roles whose links or loops turn a state into a different state
    let count = roles.sup.len();
    let mut by_root: FxHashMap<u32, Vec<(Ex, Role, Ex)>> = FxHashMap::default();
    for &(q, l, x) in &trans {
        let root = find(&mut part, q);
        if !bad[root as usize] {
            by_root.entry(root).or_default().push((q, l, x));
        }
    }
    let mut turn: FxHashMap<(Role, Role), Vec<Role>> = FxHashMap::default();
    let mut keys: Vec<DeferKey> = Vec::new();
    let mut key_zigs: Vec<(Vec<Role>, Vec<Role>)> = Vec::new();
    type KeyShape = (Vec<Role>, Vec<Role>, Vec<Role>);
    let mut key_of: FxHashMap<KeyShape, u32> = FxHashMap::default();
    let mut roots: Vec<u32> = owner.values().copied().collect();
    roots.sort_unstable();
    roots.dedup();
    // Pass 1: assign a DeferKey to each surviving unfolding
    let mut root_key: FxHashMap<u32, u32> = FxHashMap::default();
    for &root in &roots {
        if bad[root as usize] {
            continue;
        }
        if tick(1) {
            return;
        }
        let ts = by_root.get(&root).map_or(&[][..], Vec::as_slice);
        let mut labels: Vec<Role> = ts.iter().map(|t| t.1).collect();
        labels.sort_unstable();
        labels.dedup();
        // roles of links along which a state goes to a successor and returns as a
        // different state
        let mut zig: Vec<Role> = Vec::new();
        // transition labels that change a state to a different state (for loops)
        let mut loop_labels: Vec<Role> = Vec::new();
        for &(a, l, b) in ts {
            if b != a {
                loop_labels.push(l);
            }
            for &(b2, l2, c) in ts {
                if tick(1) {
                    return;
                }
                if b2 != b || c == a {
                    continue;
                }
                if !turn.contains_key(&(l, l2)) && tick(count) {
                    return;
                }
                let found = turn.entry((l, l2)).or_insert_with(|| {
                    (0..count as Role)
                        .filter(|&r| {
                            roles.sub(r, l) && roles.inv(r).is_some_and(|i| roles.sub(i, l2))
                        })
                        .collect()
                });
                zig.extend_from_slice(found);
            }
        }
        zig.sort_unstable();
        zig.dedup();
        loop_labels.sort_unstable();
        loop_labels.dedup();
        let key = match key_of.get(&(labels.clone(), zig.clone(), loop_labels.clone())) {
            Some(&k) => k,
            None => {
                if tick(count * (1 + labels.len() + loop_labels.len())) {
                    return;
                }
                let k = keys.len() as u32;
                let loop_roles: Vec<Role> = (0..count as Role)
                    .filter(|&r| {
                        loop_labels.iter().any(|&l| {
                            roles.sub(r, l) || roles.inv(r).is_some_and(|i| roles.sub(i, l))
                        })
                    })
                    .collect();
                let has_zig = !zig.is_empty() || !loop_roles.is_empty();
                keys.push(DeferKey {
                    pass: (0..count as Role)
                        .map(|r| labels.iter().any(|&l| roles.sub(r, l)))
                        .collect(),
                    labels: labels.clone(),
                    has_zig,
                });
                key_zigs.push((zig.clone(), loop_roles));
                key_of.insert((labels, zig, loop_labels), k);
                k
            }
        };
        root_key.insert(root, key);
    }
    // Pass 2: build needs, watch pairs, exist_of triggers, and conflict tags
    let mut state = vec![0u32; n];
    let mut states: Vec<DeferState> = Vec::new();
    let mut pairs: Vec<(Ex, u64)> = Vec::new();
    let mut needs: Vec<u64> = Vec::new();
    let mut conflict_tags: Vec<u32> = Vec::new();
    type RootInfo = (u32, u32, (u32, u32), (u32, u32));
    let mut root_info: FxHashMap<u32, RootInfo> = FxHashMap::default();
    let mut root_peer_tokens: FxHashMap<u32, Vec<u64>> = FxHashMap::default();
    let mut emitted_disj: FxHashMap<(u32, u32, Ex), u32> = FxHashMap::default();
    let mut next_disj_id = 0u32;
    let mut watched_exist: Vec<(u32, Role)> = Vec::new();
    let mut next_group = 0u32;
    for &root in &roots {
        let Some(&key) = root_key.get(&root) else {
            continue;
        };
        if tick(1) {
            return;
        }
        let group = next_group;
        next_group += 1;
        let e = node_of[root as usize];
        let (conj, disj) = partners
            .get(&e)
            .map_or((&[][..], &[][..]), |(c, _, d)| (c.as_slice(), d.as_slice()));
        let peers = peer_of.get(&e).map_or(&[][..], Vec::as_slice);
        let mut mine: Vec<u64> = Vec::with_capacity(conj.len() + disj.len() + peers.len());
        if tick(conj.len() + disj.len() + peers.len()) {
            return;
        }
        for &p in conj {
            let t = token(key, p);
            mine.push(t);
            pairs.push((p, t));
        }
        for &(set, own_y) in disj {
            let members = set_members.get(&set).map_or(&[][..], Vec::as_slice);
            if members.len() <= 1 {
                continue;
            }
            if members.len() == 2 {
                let other = if members[0] == own_y {
                    members[1]
                } else {
                    members[0]
                };
                if other != own_y {
                    let t = token(key, other);
                    mine.push(t);
                    pairs.push((other, t));
                }
            } else {
                let id = match emitted_disj.entry((key, set, own_y)) {
                    std::collections::hash_map::Entry::Occupied(o) => *o.get(),
                    std::collections::hash_map::Entry::Vacant(v) => {
                        let id = next_disj_id;
                        next_disj_id += 1;
                        v.insert(id);
                        let t = disj_token(key, id);
                        if tick(members.len()) {
                            return;
                        }
                        for &m in members {
                            if m != own_y {
                                pairs.push((m, t));
                            }
                        }
                        id
                    }
                };
                mine.push(disj_token(key, id));
            }
        }
        if let Some(clo) = closure.get(&e) {
            for &y in std::iter::once(&e).chain(clo) {
                let exs = ix.exist_of(ix.head(y));
                if !exs.is_empty() {
                    if tick(exs.len()) {
                        return;
                    }
                    for &(s, _) in exs {
                        mine.push(exist_token(key, s));
                        watched_exist.push((key, s));
                    }
                }
            }
        }
        let mut pub_for_peers: Vec<u64> = Vec::new();
        for &f in peers {
            if let Some(&kf) = root_key.get(&owner[&f]) {
                // when another context holds a state or filler of `f`, it publishes
                // `token(key, f)` to wake `e` from predecessors; symmetrically, `e`'s
                // states and filler publish `token(kf, e)` to wake `f`
                mine.push(token(key, f));
                pub_for_peers.push(token(kf, e));
            }
        }
        if !pub_for_peers.is_empty() {
            pub_for_peers.sort_unstable();
            pub_for_peers.dedup();
            let z = filler_of(e);
            for &t in &pub_for_peers {
                pairs.push((e, t));
                if z != NONE {
                    pairs.push((z, t));
                }
            }
            root_peer_tokens.insert(root, pub_for_peers);
        }
        let tags = if let Some(ts) = node_tags.get(&e) {
            let a = conflict_tags.len() as u32;
            conflict_tags.extend_from_slice(ts);
            (a, conflict_tags.len() as u32)
        } else {
            (0, 0)
        };
        mine.sort_unstable();
        mine.dedup();
        let need = (needs.len() as u32, (needs.len() + mine.len()) as u32);
        needs.extend(mine);
        root_info.insert(root, (key, group, need, tags));
        states.push(DeferState {
            key,
            group,
            need,
            tags,
        });
        state[e as usize] = states.len() as u32;
    }
    for &q in &members {
        if tick(1) {
            return;
        }
        let root = find(&mut part, q);
        if let Some(&(key, group, need, tags)) = root_info.get(&root) {
            states.push(DeferState {
                key,
                group,
                need,
                tags,
            });
            state[q as usize] = states.len() as u32;
            if let Some(pt) = root_peer_tokens.get(&root) {
                pairs.extend(pt.iter().map(|&t| (q, t)));
            }
        }
    }
    if states.is_empty() {
        return;
    }
    pairs.sort_unstable();
    pairs.dedup();
    let mut watch_at = vec![0u32; n + 1];
    for &(p, _) in &pairs {
        watch_at[p as usize + 1] += 1;
    }
    for i in 0..n {
        watch_at[i + 1] += watch_at[i];
    }
    let watch: Vec<u64> = pairs.iter().map(|&(_, t)| t).collect();
    // the roles of the universals whose filler is a state, and those of the at-most
    // restrictions
    let mut offered: Vec<Role> = Vec::new();
    let mut most: Vec<Role> = Vec::new();
    for e in 0..n as Ex {
        if tick(1) {
            return;
        }
        match ix.head(e).node {
            Node::Forall(s, q) if state[q as usize] != 0 => offered.push(s),
            Node::AtMost1(s, _) => most.push(s),
            _ => {}
        }
    }
    offered.sort_unstable();
    offered.dedup();
    most.sort_unstable();
    most.dedup();
    let mut zig_keys: Vec<Vec<u32>> = vec![Vec::new(); count];
    let mut loop_zig_keys: Vec<Vec<u32>> = vec![Vec::new(); count];
    for (k, (zig, lzig)) in key_zigs.iter().enumerate() {
        for &r in zig {
            zig_keys[r as usize].push(k as u32);
        }
        for &r in lzig {
            loop_zig_keys[r as usize].push(k as u32);
        }
    }
    let mut link_exist: Vec<Vec<u64>> = vec![Vec::new(); count];
    let mut succ_exist: Vec<Vec<u64>> = vec![Vec::new(); count];
    let mut loop_exist: Vec<Vec<u64>> = vec![Vec::new(); count];
    let mut back_exist: Vec<Vec<u64>> = vec![Vec::new(); count];
    watched_exist.sort_unstable_by_key(|&(k, s)| (s, k));
    watched_exist.dedup();
    if !watched_exist.is_empty() {
        let mut sub_of: Vec<Vec<Role>> = vec![Vec::new(); count];
        for r in 0..count as Role {
            let sups = roles.sup.get(r as usize).map_or(&[][..], Vec::as_slice);
            if tick(1 + sups.len()) {
                return;
            }
            for &s in sups {
                sub_of[s as usize].push(r);
            }
        }
        let mut comp_into: Vec<Vec<Role>> = vec![Vec::new(); count];
        for (&(_, r2), ts) in &roles.comp {
            if tick(1 + ts.len()) {
                return;
            }
            for &t in ts {
                comp_into[t as usize].push(r2);
            }
        }
        for v in &mut comp_into {
            v.sort_unstable();
            v.dedup();
        }
        let mut seen = vec![false; count];
        let mut stack: Vec<Role> = Vec::new();
        let mut reached: Vec<Role> = Vec::new();
        let mut i = 0usize;
        while i < watched_exist.len() {
            let s = watched_exist[i].1;
            let mut j = i + 1;
            while j < watched_exist.len() && watched_exist[j].1 == s {
                j += 1;
            }
            seen[s as usize] = true;
            stack.push(s);
            while let Some(x) = stack.pop() {
                reached.push(x);
                let subs = &sub_of[x as usize];
                let comps = &comp_into[x as usize];
                if tick(1 + subs.len() + comps.len()) {
                    return;
                }
                for &r in subs {
                    if !seen[r as usize] {
                        seen[r as usize] = true;
                        stack.push(r);
                    }
                }
                for &r in comps {
                    if !seen[r as usize] {
                        seen[r as usize] = true;
                        stack.push(r);
                    }
                }
            }
            reached.sort_unstable();
            for &(k, _) in &watched_exist[i..j] {
                if tick(1 + reached.len()) {
                    return;
                }
                let tok = exist_token(k, s);
                let key_ref = &keys[k as usize];
                for &r in &reached {
                    link_exist[r as usize].push(tok);
                    loop_exist[r as usize].push(tok);
                    if key_ref.pass[r as usize] {
                        succ_exist[r as usize].push(tok);
                    }
                }
                if key_ref.has_zig {
                    let down_tok = DOWN_BIT | tok;
                    let subs = &sub_of[s as usize];
                    if tick(subs.len()) {
                        return;
                    }
                    for &r in subs {
                        back_exist[r as usize].push(down_tok);
                    }
                }
            }
            for &x in &reached {
                seen[x as usize] = false;
            }
            reached.clear();
            i = j;
        }
        for table in [
            &mut link_exist,
            &mut succ_exist,
            &mut loop_exist,
            &mut back_exist,
        ] {
            for v in table.iter_mut() {
                v.sort_unstable();
                v.dedup();
            }
        }
    }
    let mut carry = vec![false; count];
    let mut read_succ = vec![false; count];
    let mut read_pred = vec![false; count];
    for r in 0..count as Role {
        if tick(1 + offered.len() + most.len() + keys.len()) {
            return;
        }
        let below = |r: Role, of: &[Role]| of.iter().any(|&s| roles.sub(r, s));
        let under = below(r, &offered);
        let inv = roles.inv(r);
        carry[r as usize] = under && !below(r, &most) && !inv.is_some_and(|i| below(i, &most));
        read_succ[r as usize] = under;
        read_pred[r as usize] =
            inv.is_some_and(|i| keys.iter().any(|k| k.has_zig && k.pass[i as usize]));
    }
    let h = ix.horn.as_mut().expect("a run with the Horn rules");
    h.defer = Some(Box::new(Defer {
        state,
        states,
        watch_at,
        watch,
        needs,
        conflict_tags,
        keys,
        zig_keys,
        loop_zig_keys,
        link_exist,
        succ_exist,
        loop_exist,
        back_exist,
        carry,
        read_succ,
        read_pred,
    }));
}

/// When a run defers the states of the automata (F24, "Deferred states of the Horn
/// rules").
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum DeferStates {
    /// the run that starts again after the Horn rules passed their memory budget, the
    /// default
    Retry,
    /// every run of the Horn rules, for the tests that compare the answers
    #[cfg(test)]
    Always,
    /// no run, for the tests that compare the answers
    #[cfg(test)]
    Never,
}

#[cfg(test)]
thread_local! {
    static DEFER_OVERRIDE: std::cell::Cell<Option<DeferStates>> =
        const { std::cell::Cell::new(None) };
}

/// Runs `f` with the deferring of `mode`, for the tests that compare the answers. The
/// classification reads the mode on the calling thread, and a guard restores the earlier
/// mode even when `f` panics.
#[cfg(test)]
pub fn with_defer_states<T>(mode: DeferStates, f: impl FnOnce() -> T) -> T {
    struct Restore(Option<DeferStates>);
    impl Drop for Restore {
        fn drop(&mut self) {
            DEFER_OVERRIDE.with(|c| c.set(self.0));
        }
    }
    let _restore = Restore(DEFER_OVERRIDE.with(|c| c.replace(Some(mode))));
    f()
}

fn defer_mode() -> DeferStates {
    #[cfg(test)]
    if let Some(m) = DEFER_OVERRIDE.with(|c| c.get()) {
        return m;
    }
    DeferStates::Retry
}

/// Whether every run of the Horn rules defers the states of the automata, which only a
/// test asks for.
pub fn defer_always() -> bool {
    #[cfg(test)]
    if defer_mode() == DeferStates::Always {
        return true;
    }
    false
}

/// Whether a run whose Horn rules passed their memory budget starts again with the
/// states of the automata deferred.
pub fn defer_retries() -> bool {
    defer_mode() == DeferStates::Retry
}

/// Marks the expressions that [`HornIx::ABSORBED`] describes, as the greatest set
/// closed under its definition, or marks none when `stop` says the run's deadline or
/// cancellation came. The work is linear in the told subsumptions: a rejected candidate
/// rejects the candidates whose told subsumers it is. A run with individuals marks none
/// unless [`super::index::Index::individuals_are_roots_only`] holds on the normalized
/// index, since otherwise a successor that R3 would extend can stand for an individual,
/// which then takes the filler as a subsumer of its own (F24, "The Horn rules with
/// individuals").
pub fn absorb(ix: &mut super::index::Index, stop: &dyn Fn() -> bool) {
    if !ix.individuals_are_roots_only(stop) {
        return;
    }
    let n = ix
        .horn
        .as_ref()
        .expect("a run with the Horn rules")
        .flags
        .len();
    let mut work = 0usize;
    let mut tick = |w: usize| {
        let before = work;
        work += w;
        before / POLL_WORK != work / POLL_WORK && stop()
    };
    let mut global = vec![false; n];
    let mut stack = vec![TOP];
    while let Some(x) = stack.pop() {
        if !std::mem::replace(&mut global[x as usize], true) {
            let told = ix.told_of(ix.head(x));
            if tick(1 + told.len()) {
                return;
            }
            stack.extend(told.iter().copied());
        }
    }
    let top_atmost = &ix
        .horn
        .as_ref()
        .expect("a run with the Horn rules")
        .top_atmost;
    if !top_atmost.is_empty() {
        for (e, g) in global.iter_mut().enumerate() {
            if tick(1) {
                return;
            }
            if let Node::AtMost1(s, b) = ix.head(e as Ex).node
                && top_atmost.binary_search(&(s, b)).is_ok()
            {
                *g = true;
            }
        }
    }
    let flags = &ix.horn.as_ref().expect("a run with the Horn rules").flags;
    let inert = |e: Ex| {
        let h = ix.head(e);
        matches!(h.node, Node::Class(_) | Node::Fresh(_))
            && ix.conj_of(h).is_empty()
            && ix.exist_of(h).is_empty()
            && ix.disjoint_of(h).is_empty()
            && flags
                .get(e as usize)
                .is_none_or(|&f| f & HornIx::FILLER == 0)
    };
    let mut cand: Vec<bool> = (0..n as Ex).map(|e| e != TOP && inert(e)).collect();
    // the candidates each expression is a told subsumer of, and the candidates with a
    // told subsumer that is neither held by ⊤ nor a candidate; a universal among the
    // told subsumers is never absorbed, since R4 takes its filler back to the
    // predecessor that gave the successor the class
    let mut below: Vec<Vec<Ex>> = vec![Vec::new(); n];
    let mut out: Vec<Ex> = Vec::new();
    for e in 0..n {
        if !cand[e] {
            continue;
        }
        let told = ix.told_of(ix.head(e as Ex));
        if tick(1 + told.len()) {
            return;
        }
        let mut ok = true;
        for &t in told {
            if !global[t as usize] {
                below[t as usize].push(e as Ex);
                ok &= cand[t as usize];
            }
        }
        if !ok {
            out.push(e as Ex);
        }
    }
    for &e in &out {
        cand[e as usize] = false;
    }
    while let Some(x) = out.pop() {
        if tick(1 + below[x as usize].len()) {
            return;
        }
        for &e in &below[x as usize] {
            if std::mem::replace(&mut cand[e as usize], false) {
                out.push(e);
            }
        }
    }
    let flags = &mut ix.horn.as_mut().expect("a run with the Horn rules").flags;
    for (e, c) in cand.into_iter().enumerate() {
        if c {
            flags[e] |= HornIx::ABSORBED;
        }
    }
}

/// A nondeterministic automaton over roles, with ε-transitions as `None`.
#[derive(Clone, Debug, Default)]
pub struct Nfa {
    pub states: u32,
    pub start: u32,
    pub end: u32,
    pub trans: Vec<(u32, Option<Role>, u32)>,
}

/// An automaton without ε-transitions and with only the states that its start reaches,
/// which accepts from each state what the [`Nfa`] it comes from accepts there.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct EpsFree {
    pub states: u32,
    pub start: u32,
    pub finals: Vec<bool>,
    pub trans: Vec<(u32, Role, u32)>,
    /// for each state, whether a transition enters it
    pub entered: Vec<bool>,
    /// for each state, whether a transition leaves it
    pub left: Vec<bool>,
}

impl Nfa {
    /// The labels of the transitions into the final states of [`Nfa::eps_free`], sorted,
    /// or `None` when its start is final, found without building the closure: a labelled
    /// transition from a state that the start reaches to one whose ε-transitions reach the
    /// end. The work is linear in the automaton up to the sort of the labels, and it polls
    /// `stop` every [`POLL_WORK`] steps and once more after the sort. Its scratch is a few
    /// words for each state and transition, of which it counts an upper bound before it
    /// allocates and refuses past `limit` bytes, as the role box refuses its closure.
    pub fn final_labels(
        &self,
        limit: Option<usize>,
        stop: &dyn Fn() -> bool,
    ) -> Result<Option<Vec<Role>>, Halt> {
        // an upper bound: the two lists of each state and their entries, the two marks of
        // each state, a stack that holds at most every transition's target once more than
        // the transitions, and the labels, each vector at up to twice its length by growth
        let (n, m) = (self.states as usize, self.trans.len());
        let bytes = n * (2 * 24 + 2) + 2 * (2 * m * 4 + (m + 1) * 4 + m * 4);
        if limit.is_some_and(|l| bytes > l) {
            return Err(Halt::Memory(bytes));
        }
        let mut work = 0usize;
        let mut tick = || {
            work += 1;
            if work.is_multiple_of(POLL_WORK) && stop() {
                Err(Halt::Stopped)
            } else {
                Ok(())
            }
        };
        let n = self.states as usize;
        let mut back: Vec<Vec<u32>> = vec![Vec::new(); n];
        let mut out: Vec<Vec<u32>> = vec![Vec::new(); n];
        for &(p, l, q) in &self.trans {
            tick()?;
            out[p as usize].push(q);
            if l.is_none() {
                back[q as usize].push(p);
            }
        }
        let mut ends = vec![false; n];
        let mut stack = vec![self.end];
        while let Some(x) = stack.pop() {
            tick()?;
            if !std::mem::replace(&mut ends[x as usize], true) {
                stack.extend(back[x as usize].iter().copied());
            }
        }
        if ends[self.start as usize] {
            return Ok(None);
        }
        let mut reached = vec![false; n];
        let mut stack = vec![self.start];
        while let Some(x) = stack.pop() {
            tick()?;
            if !std::mem::replace(&mut reached[x as usize], true) {
                stack.extend(out[x as usize].iter().copied());
            }
        }
        let mut ls: Vec<Role> = Vec::new();
        for &(p, l, q) in &self.trans {
            tick()?;
            if let Some(l) = l
                && reached[p as usize]
                && ends[q as usize]
            {
                ls.push(l);
            }
        }
        ls.sort_unstable();
        ls.dedup();
        if stop() {
            return Err(Halt::Stopped);
        }
        Ok(Some(ls))
    }

    /// The automaton with its ε-transitions closed over: a state takes the transitions of
    /// the states its ε-transitions reach, and is final when one of them is the end.
    pub fn eps_free(&self) -> EpsFree {
        let n = self.states as usize;
        let mut eps: Vec<Vec<u32>> = vec![Vec::new(); n];
        let mut labeled: Vec<Vec<(Role, u32)>> = vec![Vec::new(); n];
        for &(p, l, q) in &self.trans {
            match l {
                None => eps[p as usize].push(q),
                Some(l) => labeled[p as usize].push((l, q)),
            }
        }
        // the visits of the closures, marked by the state each started from
        let mut seen: Vec<u32> = vec![u32::MAX; n];
        let mut closure = |p: u32| -> Vec<u32> {
            let mut stack = vec![p];
            let mut out = Vec::new();
            while let Some(x) = stack.pop() {
                if std::mem::replace(&mut seen[x as usize], p) == p {
                    continue;
                }
                out.push(x);
                stack.extend(eps[x as usize].iter().copied());
            }
            out
        };
        // the states the start reaches, renumbered in the order they are found
        let mut id: Vec<Option<u32>> = vec![None; n];
        let mut order = vec![self.start];
        id[self.start as usize] = Some(0);
        let mut finals = Vec::new();
        let mut trans = Vec::new();
        let mut at = 0;
        while at < order.len() {
            let p = order[at];
            let c = closure(p);
            finals.push(c.contains(&self.end));
            for x in c {
                for &(l, q) in &labeled[x as usize] {
                    let q = *id[q as usize].get_or_insert_with(|| {
                        order.push(q);
                        order.len() as u32 - 1
                    });
                    trans.push((at as u32, l, q));
                }
            }
            at += 1;
        }
        trans.sort_unstable();
        trans.dedup();
        let states = order.len();
        let mut entered = vec![false; states];
        let mut left = vec![false; states];
        for &(p, _, q) in &trans {
            left[p as usize] = true;
            entered[q as usize] = true;
        }
        EpsFree {
            states: states as u32,
            start: 0,
            finals,
            trans,
            entered,
            left,
        }
    }
}

/// Which universals on `owl:Thing` a run makes for the ranges of the roles that chains
/// reach (roadmap item 693).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum RangeUniversals {
    /// every one but those whose paths the ranges of their last links cover, the default
    Covered,
    /// every one, for comparison in tests
    #[cfg(test)]
    Keep,
    /// none, which is incomplete and only the tests use, to show which answers need them
    #[cfg(test)]
    Drop,
}

#[cfg(test)]
thread_local! {
    static RANGES_OVERRIDE: std::cell::Cell<Option<RangeUniversals>> =
        const { std::cell::Cell::new(None) };
}

/// Runs `f` with the range universals of `mode`, for the tests that compare the forms.
/// The normalization runs on the calling thread, so the override reaches it, and a guard
/// restores the earlier mode even when `f` panics.
#[cfg(test)]
pub fn with_range_universals<T>(mode: RangeUniversals, f: impl FnOnce() -> T) -> T {
    struct Restore(Option<RangeUniversals>);
    impl Drop for Restore {
        fn drop(&mut self) {
            RANGES_OVERRIDE.with(|c| c.set(self.0));
        }
    }
    let _restore = Restore(RANGES_OVERRIDE.with(|c| c.replace(Some(mode))));
    f()
}

/// The range universals of a run, with an override for tests.
pub fn range_universals() -> RangeUniversals {
    #[cfg(test)]
    if let Some(m) = RANGES_OVERRIDE.with(|c| c.get()) {
        return m;
    }
    RangeUniversals::Covered
}

/// Whether the table of existentials keeps the negative existential restrictions that
/// the automata unfold (roadmap item 693).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum UnfoldedExist {
    /// each one whose automaton keeps the word of one letter leaves the table, the default
    Dropped,
    /// every one stays, for comparison in tests
    #[cfg(test)]
    Kept,
}

#[cfg(test)]
thread_local! {
    static UNFOLDED_OVERRIDE: std::cell::Cell<Option<UnfoldedExist>> =
        const { std::cell::Cell::new(None) };
}

/// Runs `f` with the table of existentials of `mode`, for the tests that compare the
/// forms. The index builds on the calling thread, so the override reaches it, and a guard
/// restores the earlier mode even when `f` panics.
#[cfg(test)]
pub fn with_unfolded_exist<T>(mode: UnfoldedExist, f: impl FnOnce() -> T) -> T {
    struct Restore(Option<UnfoldedExist>);
    impl Drop for Restore {
        fn drop(&mut self) {
            UNFOLDED_OVERRIDE.with(|c| c.set(self.0));
        }
    }
    let _restore = Restore(UNFOLDED_OVERRIDE.with(|c| c.replace(Some(mode))));
    f()
}

/// The table of existentials of a run, with an override for tests.
pub fn unfolded_exist() -> UnfoldedExist {
    #[cfg(test)]
    if let Some(m) = UNFOLDED_OVERRIDE.with(|c| c.get()) {
        return m;
    }
    UnfoldedExist::Dropped
}

/// Whether the told ranges already give `c` at the end of every path that implies `r`,
/// so that `⊤ ⊑ ∀r.c` adds nothing (roadmap item 693, F24's section on the Horn rules).
/// `told` holds the roles that have `c` as a told range. The last letter of every word
/// that the automaton of `r` accepts labels a transition into a final state, and the test
/// asks of each such label `l` that `l` or a role above it, `r` included, be in `told`. The index gives the target of every link
/// by a role under `l` the ranges of that role and its superroles, and the source of
/// every link by a role under `l⁻` the same ranges through `∃l⁻.⊤ ⊑ c`
/// ([`super::index`]'s `horn_index`), and a loop takes the ranges of its role and its
/// inverse. The empty word, which a final start would accept, and the top property,
/// which relates every pair, are left to the universal.
fn ends_in_range(
    rb: &mut RoleBox,
    labels: &mut FxHashMap<Role, Option<Vec<Role>>>,
    told: &[Role],
    tops: &[Role],
    r: Role,
    limit: Option<usize>,
    stop: &dyn Fn() -> bool,
) -> Result<bool, Halt> {
    if tops.contains(&r) {
        return Ok(false);
    }
    // the labels into final states, once for each role whatever its ranges
    let ls = match labels.entry(r) {
        std::collections::hash_map::Entry::Occupied(e) => e.into_mut(),
        std::collections::hash_map::Entry::Vacant(e) => {
            let ls = match rb.autos.get(&r) {
                Some(a) => a.final_labels(limit, stop)?,
                None => match rb.auto(r, &mut Vec::new()) {
                    Some(a) => a.final_labels(limit, stop)?,
                    None => None,
                },
            };
            e.insert(ls.filter(|ls| !ls.is_empty()))
        }
    };
    let Some(ls) = ls else {
        return Ok(false);
    };
    // a test for each pair of a label and a top or told property, polling the stop
    let mut work = 0usize;
    let mut tick = || {
        work += 1;
        if work.is_multiple_of(POLL_WORK) && stop() {
            Err(Halt::Stopped)
        } else {
            Ok(())
        }
    };
    for &l in ls.iter() {
        let mut top = false;
        for &t in tops {
            tick()?;
            top |= t == l;
        }
        if top {
            return Ok(false);
        }
        let mut found = false;
        for &l2 in told {
            tick()?;
            if rb.sub(l, l2) {
                found = true;
                break;
            }
        }
        if !found {
            return Ok(false);
        }
    }
    if work >= POLL_WORK && stop() {
        return Err(Halt::Stopped);
    }
    Ok(true)
}

/// How far a run reduces the automata that unfold its universals (roadmap item 693):
/// 0 leaves them as the ε-closure gives them, 1 merges the states that accept the same
/// words by the same transitions, 2 also drops a transition that another from the same
/// state to the same target covers by a superrole, and 3, the default, first drops the
/// transitions by roles that no link or loop of the run can have.
pub fn reduction() -> u8 {
    3
}

/// The steps a reduction of one automaton takes at most. A step is a state or a transition
/// that a pass visits, a comparison of a sort, or a comparison of a search in a superrole
/// list, and each pass charges an upper bound of its steps before it starts:
///
/// * the start of a refinement, a step for each state and transition, which lists each
///   state's transitions;
/// * a round of the refinement, a step for each state and `1 + ⌈log2(d + 1)⌉` for each of
///   the `d` transitions of a state, which builds, sorts and hashes the state's signature;
/// * the quotient of a refinement, `1 + ⌈log2(m + 1)⌉` for each of the `m` transitions,
///   which its sort takes, charged before the first round;
/// * a pass over the covered transitions, twice that for its two sorts, and for each
///   group of `g` transitions with one source and one target `2·g²` lookups in the role
///   hierarchy, each of [`log_steps`] of the longest superrole list.
///
/// The automata of the ORE 2015 files and of Uberon need thousands of steps.
const REDUCE_WORK: usize = 1 << 24;

/// The steps that a sort takes for each of `n` elements, and a binary search among `n`:
/// `1 + ⌈log2(n + 1)⌉`.
pub(super) fn log_steps(n: usize) -> usize {
    1 + (usize::BITS - n.leading_zeros()) as usize
}

impl EpsFree {
    /// Reduces the automaton without changing what its states stand for in an unfolding.
    /// A state stands for the universal over every word it accepts, and a universal on a
    /// role holds on the role's subroles, so two reductions keep each state's meaning.
    ///
    /// * States that are final alike and have the same transitions to the same states,
    ///   up to this merge, accept the same words and become one state. The merge is the
    ///   coarsest one of this kind.
    /// * With `covered`, a transition by `l` to a state goes when the same source has a
    ///   transition to the same state by a role that `l` is under: every link by `l` is
    ///   a link by that role, so the other transition's universal reaches every element
    ///   this one's would. Of two transitions by equivalent roles the one with the lower
    ///   id stays.
    ///
    /// The two alternate until neither applies, since a dropped transition can make two
    /// states alike. `sub(r, s)` says whether `r` is under `s`, and `sub_cost` is the
    /// steps one call of it takes at most.
    ///
    /// The work is bounded by [`REDUCE_WORK`] steps, counted by the automaton's size and
    /// `sub_cost` alone, so that a run reduces an automaton the same way every time. A
    /// pass that would pass the bound is left out, and the automaton stays as the passes
    /// before it left it, which is a valid automaton for the unfolding at every point. A
    /// long path, whose refinement takes a round for each state, is the case, and so is
    /// a state with thousands of transitions into one target.
    pub fn reduce(&mut self, covered: bool, sub: &dyn Fn(Role, Role) -> bool, sub_cost: usize) {
        self.reduce_within(covered, sub, sub_cost, REDUCE_WORK);
    }

    /// [`EpsFree::reduce`] with `work` steps, and the steps it leaves.
    fn reduce_within(
        &mut self,
        covered: bool,
        sub: &dyn Fn(Role, Role) -> bool,
        sub_cost: usize,
        mut work: usize,
    ) -> usize {
        loop {
            let merged = self.merge_alike(&mut work);
            let dropped = covered && self.drop_covered(sub, sub_cost.max(1), &mut work);
            if !merged && !dropped {
                return work;
            }
        }
    }

    /// Takes `cost` steps from `work` and says whether they were there. A pass that the
    /// bound refuses ends the reduction, so nothing is left for a later one.
    fn charge(work: &mut usize, cost: usize) -> bool {
        if *work < cost {
            *work = 0;
            return false;
        }
        *work -= cost;
        true
    }

    /// Merges the states of the coarsest partition whose blocks are final alike and have
    /// the same transitions into the same blocks, and says whether any merged.
    fn merge_alike(&mut self, work: &mut usize) -> bool {
        let n = self.states as usize;
        let m = self.trans.len();
        // the lists of each state's transitions and the first partition
        if !Self::charge(work, n.saturating_add(m)) {
            return false;
        }
        let mut out: Vec<Vec<(Role, u32)>> = vec![Vec::new(); n];
        for &(p, l, q) in &self.trans {
            out[p as usize].push((l, q));
        }
        // a round builds, sorts and hashes each state's signature
        let round = out.iter().fold(n, |c, o| {
            c.saturating_add(o.len().saturating_mul(log_steps(o.len())))
        });
        // the quotient's sort
        if !Self::charge(work, m.saturating_mul(log_steps(m))) {
            return false;
        }
        let mut block: Vec<u32> = self.finals.iter().map(|&f| f as u32).collect();
        let mut blocks = 0usize;
        loop {
            // a refinement that the bound cuts short is no partition to merge by
            if !Self::charge(work, round) {
                return false;
            }
            // sized for a block of each state, so that it never grows
            let mut ids: FxHashMap<(u32, Vec<(Role, u32)>), u32> =
                FxHashMap::with_capacity_and_hasher(n, Default::default());
            let mut next = Vec::with_capacity(n);
            for s in 0..n {
                let mut sig: Vec<(Role, u32)> = out[s]
                    .iter()
                    .map(|&(l, q)| (l, block[q as usize]))
                    .collect();
                sig.sort_unstable();
                sig.dedup();
                let k = ids.len() as u32;
                next.push(*ids.entry((block[s], sig)).or_insert(k));
            }
            let stable = ids.len() == blocks;
            blocks = ids.len();
            block = next;
            if stable {
                break;
            }
        }
        if blocks == n {
            return false;
        }
        // the blocks in the order of their first states, so that the start stays first
        // when it was
        let mut finals = vec![false; blocks];
        for s in 0..n {
            finals[block[s] as usize] = self.finals[s];
        }
        let mut trans: Vec<(u32, Role, u32)> = self
            .trans
            .iter()
            .map(|&(p, l, q)| (block[p as usize], l, block[q as usize]))
            .collect();
        trans.sort_unstable();
        trans.dedup();
        self.start = block[self.start as usize];
        self.states = blocks as u32;
        self.finals = finals;
        self.trans = trans;
        self.mark();
        true
    }

    /// Drops the transitions that another from the same state to the same target covers
    /// by a superrole, and says whether any went.
    fn drop_covered(
        &mut self,
        sub: &dyn Fn(Role, Role) -> bool,
        sub_cost: usize,
        work: &mut usize,
    ) -> bool {
        let m = self.trans.len();
        // the sort by source and target here, and the sort of what stays
        if !Self::charge(work, m.saturating_mul(log_steps(m)).saturating_mul(2)) {
            return false;
        }
        // a transition is compared with those of its source and target, which are a run
        // of this order
        let mut by: Vec<(u32, u32, Role)> = self.trans.iter().map(|&(p, l, q)| (p, q, l)).collect();
        by.sort_unstable();
        let pairs = by
            .chunk_by(|a, b| (a.0, a.1) == (b.0, b.1))
            .fold(0usize, |c, g| {
                c.saturating_add(g.len().saturating_mul(g.len()))
            });
        // two lookups for a pair
        if !Self::charge(work, pairs.saturating_mul(sub_cost).saturating_mul(2)) {
            return false;
        }
        let mut kept: Vec<(u32, Role, u32)> = Vec::with_capacity(m);
        for g in by.chunk_by(|a, b| (a.0, a.1) == (b.0, b.1)) {
            for &(p, q, l) in g {
                let covered = g
                    .iter()
                    .any(|&(_, _, l2)| l2 != l && sub(l, l2) && !(sub(l2, l) && l < l2));
                if !covered {
                    kept.push((p, l, q));
                }
            }
        }
        if kept.len() == m {
            return false;
        }
        kept.sort_unstable();
        self.trans = kept;
        self.mark();
        true
    }

    /// Drops the transitions by roles that `live` does not hold of, the transitions into
    /// states that reach no final state, and the states the start no longer reaches.
    /// `live(l)` says whether a universal on `l` can apply to anything, which it cannot
    /// when no link or loop of the run is under `l` or under its inverse. A universal by
    /// such a role is vacuous, and a state that reaches no final state stands for a
    /// universal with no consequence. The roles of the dropped transitions go to `dead`.
    pub fn prune(&mut self, live: &dyn Fn(Role) -> bool, dead: &mut Vec<Role>) {
        let n = self.states as usize;
        self.trans.retain(|&(_, l, _)| {
            let keep = live(l);
            if !keep {
                dead.push(l);
            }
            keep
        });
        // the states that reach a final state, from the final states against the
        // transitions
        let mut into: Vec<Vec<u32>> = vec![Vec::new(); n];
        for &(p, _, q) in &self.trans {
            into[q as usize].push(p);
        }
        let mut useful = self.finals.clone();
        let mut todo: Vec<u32> = (0..n as u32).filter(|&s| useful[s as usize]).collect();
        while let Some(q) = todo.pop() {
            for &p in &into[q as usize] {
                if !useful[p as usize] {
                    useful[p as usize] = true;
                    todo.push(p);
                }
            }
        }
        self.trans.retain(|&(_, _, q)| useful[q as usize]);
        // the states the start reaches, numbered in the order a search from it finds
        // them; the transitions are sorted by source
        let mut id: Vec<Option<u32>> = vec![None; n];
        let mut order = vec![self.start];
        id[self.start as usize] = Some(0);
        let mut at = 0;
        while at < order.len() {
            let p = order[at];
            let from = self.trans.partition_point(|t| t.0 < p);
            for &(_, _, q) in self.trans[from..].iter().take_while(|t| t.0 == p) {
                if id[q as usize].is_none() {
                    id[q as usize] = Some(order.len() as u32);
                    order.push(q);
                }
            }
            at += 1;
        }
        self.finals = order.iter().map(|&s| self.finals[s as usize]).collect();
        self.trans = self
            .trans
            .iter()
            .filter_map(|&(p, l, q)| Some((id[p as usize]?, l, id[q as usize]?)))
            .collect();
        self.trans.sort_unstable();
        self.start = 0;
        self.states = order.len() as u32;
        self.mark();
    }

    /// Marks the states that a transition enters and those that one leaves.
    fn mark(&mut self) {
        let n = self.states as usize;
        self.entered = vec![false; n];
        self.left = vec![false; n];
        for &(p, _, q) in &self.trans {
            self.left[p as usize] = true;
            self.entered[q as usize] = true;
        }
    }
}

impl Nfa {
    fn state(&mut self) -> u32 {
        self.states += 1;
        self.states - 1
    }

    /// Adds a copy of `sub` between `from` and `to`.
    fn embed(&mut self, from: u32, sub: &Nfa, to: u32) {
        let off = self.states;
        self.states += sub.states;
        self.trans.push((from, None, sub.start + off));
        self.trans.push((sub.end + off, None, to));
        self.trans
            .extend(sub.trans.iter().map(|&(a, l, b)| (a + off, l, b + off)));
    }
}

/// The role box of a Horn run: the closure of the role inclusions under inverses, the
/// chains with their mirror images, which roles are simple and the automata.
pub(super) struct RoleBox {
    sup: Vec<Vec<Role>>,
    chains: Vec<(Vec<Role>, Role)>,
    simple: Vec<bool>,
    pub(super) autos: FxHashMap<Role, Nfa>,
    states: usize,
}

impl RoleBox {
    /// The steps one call of [`RoleBox::sub`] takes at most, a search in the longest
    /// superrole list, for the bound of [`EpsFree::reduce`].
    pub(super) fn sub_cost(&self) -> usize {
        log_steps(self.sup.iter().map(Vec::len).max().unwrap_or(0))
    }

    pub(super) fn sub(&self, r: Role, s: Role) -> bool {
        r == s
            || self
                .sup
                .get(r as usize)
                .is_some_and(|v| v.binary_search(&s).is_ok())
    }

    fn equiv(&self, r: Role, s: Role) -> bool {
        self.sub(r, s) && self.sub(s, r)
    }

    pub(super) fn simple(&self, r: Role) -> bool {
        self.simple.get(r as usize).copied().unwrap_or(true)
    }

    /// The role box, or why it stopped: its closure passed `limit` bytes, or `stop`
    /// said the run's deadline or cancellation came, as the index's closure of the roles
    /// checks.
    pub(super) fn new(
        it: &Interner,
        role_subs: &[(Role, Role)],
        chains: &[(Vec<Role>, Role)],
        limit: Option<usize>,
        stop: &dyn Fn() -> bool,
    ) -> Result<RoleBox, Halt> {
        let n = it.roles.len();
        let inv = inverses(it);
        let mut direct: Vec<Vec<Role>> = vec![Vec::new(); n];
        for &(r, s) in role_subs {
            direct[r as usize].push(s);
        }
        let mut bytes = 0usize;
        let mut work = 0usize;
        let mut sup: Vec<Vec<Role>> = Vec::with_capacity(n);
        for r in 0..n as Role {
            let mut seen: BTreeSet<Role> = BTreeSet::new();
            let mut stack = vec![r];
            while let Some(x) = stack.pop() {
                work += 1;
                if work.is_multiple_of(POLL_WORK) && stop() {
                    return Err(Halt::Stopped);
                }
                if seen.insert(x) {
                    stack.extend(direct[x as usize].iter().copied());
                }
            }
            bytes += 48 + seen.len() * 8;
            if limit.is_some_and(|l| bytes > l) {
                return Err(Halt::Memory(bytes));
            }
            sup.push(seen.into_iter().collect());
        }
        let mut all: Vec<(Vec<Role>, Role)> = Vec::with_capacity(2 * chains.len());
        for (ops, t) in chains {
            all.push((ops.clone(), *t));
            let mirror: Option<Vec<Role>> = ops
                .iter()
                .rev()
                .map(|&o| Some(inv[o as usize]).filter(|&i| i != NO_ROLE))
                .collect();
            if let (Some(m), Some(i)) = (mirror, Some(inv[*t as usize]).filter(|&i| i != NO_ROLE)) {
                all.push((m, i));
            }
        }
        all.sort();
        all.dedup();
        let mut simple = vec![true; n];
        for (_, t) in &all {
            for &s in &sup[*t as usize] {
                simple[s as usize] = false;
            }
        }
        Ok(RoleBox {
            sup,
            chains: all,
            simple,
            autos: FxHashMap::default(),
            states: 0,
        })
    }

    /// The automaton of a role, whose words are the role paths that imply it, built as
    /// Horrocks, Kutz and Sattler do. `None` when the role inclusions are not regular or
    /// the automata pass [`MAX_STATES`].
    pub(super) fn auto(&mut self, r: Role, stack: &mut Vec<Role>) -> Option<Nfa> {
        if let Some(a) = self.autos.get(&r) {
            return Some(a.clone());
        }
        if stack.iter().any(|&s| self.equiv(s, r)) {
            return None;
        }
        stack.push(r);
        let mut a = Nfa::default();
        a.start = a.state();
        a.end = a.state();
        a.trans.push((a.start, Some(r), a.end));
        let chains: Vec<(Vec<Role>, Role)> = self
            .chains
            .iter()
            .filter(|(_, t)| self.sub(*t, r))
            .cloned()
            .collect();
        let mut below: Vec<Role> = Vec::new();
        for (ops, t) in chains {
            if !self.equiv(t, r) {
                // a chain under a role strictly below r: the automaton of that role
                if !below.contains(&t) {
                    below.push(t);
                    let sub = self.auto(t, stack)?;
                    a.embed(a.start, &sub, a.end);
                }
                continue;
            }
            let n = ops.len();
            let first = self.equiv(ops[0], r);
            let last = self.equiv(ops[n - 1], r);
            let (from, mid, to) = match (first, last) {
                (true, true) if n == 2 => {
                    a.trans.push((a.end, None, a.start));
                    continue;
                }
                (true, true) => return None,
                (true, false) => (a.end, &ops[1..], a.end),
                (false, true) => (a.start, &ops[..n - 1], a.start),
                (false, false) => (a.start, &ops[..], a.end),
            };
            let mut cur = from;
            for (k, &op) in mid.iter().enumerate() {
                let next = if k + 1 == mid.len() { to } else { a.state() };
                if self.simple(op) {
                    a.trans.push((cur, Some(op), next));
                } else {
                    let sub = self.auto(op, stack)?;
                    a.embed(cur, &sub, next);
                }
                cur = next;
            }
        }
        stack.pop();
        self.states += a.states as usize;
        if self.states > MAX_STATES {
            return None;
        }
        self.autos.insert(r, a.clone());
        Some(a)
    }
}

/// The inverse of each role of the interner, [`NO_ROLE`] for a role without one.
pub fn inverses(it: &Interner) -> Vec<Role> {
    let mut inv = vec![NO_ROLE; it.roles.len()];
    for (r, name) in it.roles.iter().enumerate() {
        let other = match name {
            RoleName::Object(p) => it.role_id(&RoleName::Inverse(p.clone())),
            RoleName::Inverse(p) => it.role_id(&RoleName::Object(p.clone())),
            _ => None,
        };
        if let Some(o) = other {
            inv[r] = o;
        }
    }
    inv
}

/// Why an axiom stays left out.
type Why = &'static str;

/// What one axiom adds, kept apart until the whole axiom is normalized.
#[derive(Default)]
struct Out {
    subs: Vec<(Ex, Ex)>,
    disjoint: Vec<Vec<Ex>>,
    ranges: Vec<(Role, Ex)>,
    role_subs: Vec<(Role, Role)>,
    chains: Vec<(Vec<Role>, Role)>,
    reflexive: Vec<Role>,
    clash: Vec<(Role, Role)>,
    premises: Vec<Ex>,
    /// the data axioms of checker components, as the EL normalization keeps them
    dt_ranges: Vec<(Role, super::dtcheck::range::Rid)>,
    dt_disjoint: Vec<(Role, Role)>,
    functional: Vec<Role>,
    individuals: Vec<Ex>,
}

impl Out {
    fn bytes(&self) -> usize {
        self.subs.capacity() * 8
            + self
                .disjoint
                .iter()
                .map(|d| 24 + d.capacity() * 4)
                .sum::<usize>()
            + self.disjoint.capacity() * 24
            + self.ranges.capacity() * 8
            + self.role_subs.capacity() * 8
            + self
                .chains
                .iter()
                .map(|(c, _)| 32 + c.capacity() * 4)
                .sum::<usize>()
            + self.chains.capacity() * 32
            + self.reflexive.capacity() * 4
            + self.clash.capacity() * 8
            + self.premises.capacity() * 4
            + self.dt_ranges.capacity() * 8
            + self.dt_disjoint.capacity() * 8
            + self.functional.capacity() * 4
            + self.individuals.capacity() * 4
    }

    fn commit(self, ax: &mut Axioms, h: &mut HornAx) {
        ax.subs.extend(self.subs);
        ax.disjoint.extend(self.disjoint);
        ax.ranges.extend(self.ranges);
        ax.role_subs.extend(self.role_subs);
        ax.chains.extend(self.chains);
        ax.reflexive.extend(self.reflexive);
        if h.clash.is_empty() && h.clash.capacity() == 0 {
            h.clash = self.clash;
        } else {
            h.clash.extend(self.clash);
        }
        h.premises.extend(self.premises);
        ax.dt_ranges.extend(self.dt_ranges);
        if ax.dt_disjoint.is_empty() && ax.dt_disjoint.capacity() == 0 {
            ax.dt_disjoint = self.dt_disjoint;
        } else {
            ax.dt_disjoint.extend(self.dt_disjoint);
        }
        ax.functional.extend(self.functional);
        ax.individuals.extend(self.individuals);
    }
}

/// Lazily initialized memory budget tracker for role-pair generation.
///
/// When `limit` is `None` or no candidate emits role pairs, neither `ax.bytes()` nor
/// `it.dt_run_static_bytes()` is walked. Once a bounded pair-emitting path first checks
/// the budget, both immutable baselines are cached so every subsequent check is O(1)
/// using the live interner size and incrementally tracked output bytes.
pub(super) struct PairBudget<'a> {
    limit: Option<usize>,
    ax: &'a Axioms,
    ax_bytes: Option<usize>,
    dt_static_bytes: Option<usize>,
    fixed_bytes: usize,
    accum_bytes: usize,
    /// the build's budget, which admits the checks too, with its floor, the caller's
    /// limit and its pool grant, and holds the accumulated bytes while they live
    pool: Option<std::sync::Arc<super::numeric::Budget>>,
}

impl<'a> PairBudget<'a> {
    pub(super) fn new(limit: Option<usize>, ax: &'a Axioms) -> Self {
        Self {
            limit,
            ax,
            ax_bytes: None,
            dt_static_bytes: None,
            fixed_bytes: 0,
            accum_bytes: 0,
            pool: None,
        }
    }

    /// A budget whose checks are also admitted by the build's budget that the interner's
    /// ranges hold, when the caller's limit or its pool can refuse and the build has
    /// started the normalization's pairs. A check brings the build's baseline up to the
    /// interner and the axioms, so growth that a conversion transferred into it is
    /// counted once, and the accumulated bytes stay held in the build's budget while they
    /// live, so admissions between checks see them.
    pub(super) fn pooled(mut self, it: &Interner) -> Self {
        self.pool = it
            .ranges
            .budget
            .as_ref()
            .filter(|b| b.may_refuse() && b.pair_base().is_some())
            .cloned();
        self
    }

    pub(super) fn is_bounded(&self) -> bool {
        self.limit.is_some() || self.pool.is_some()
    }

    pub(super) fn set_fixed(&mut self, bytes: usize) {
        if self.is_bounded() {
            self.fixed_bytes = bytes;
            self.hold();
        }
    }

    pub(super) fn add_accum(&mut self, bytes: usize) {
        if self.is_bounded() {
            self.accum_bytes = self.accum_bytes.saturating_add(bytes);
            self.hold();
        }
    }

    pub(super) fn set_accum(&mut self, bytes: usize) {
        if self.is_bounded() {
            self.accum_bytes = bytes;
            self.hold();
        }
    }

    fn hold(&self) {
        if let Some(b) = &self.pool {
            b.hold_pairs(self.fixed_bytes.saturating_add(self.accum_bytes));
        }
    }

    pub(super) fn init_baseline_poll(
        &mut self,
        it: &Interner,
        tick: &mut impl FnMut(usize) -> Result<(), Halt>,
    ) -> Result<(), Halt> {
        if !self.is_bounded() {
            return Ok(());
        }
        if self.limit.is_some() && self.ax_bytes.is_none() {
            self.ax_bytes = Some(self.ax.bytes_poll(tick)?);
        }
        if self.dt_static_bytes.is_none() {
            self.dt_static_bytes = Some(it.dt_run_static_bytes_poll(&mut || tick(1))?);
        }
        Ok(())
    }

    pub(super) fn check(&mut self, it: &Interner, extra_bytes: usize) -> Result<(), Halt> {
        if !self.is_bounded() {
            return Ok(());
        }
        let dt_static = *self
            .dt_static_bytes
            .get_or_insert_with(|| it.dt_run_static_bytes());
        let it_bytes = it
            .core_bytes()
            .checked_add(dt_static)
            .and_then(|t| t.checked_add(it.dt_run_memo_bytes()))
            .ok_or(Halt::Memory(usize::MAX))?;
        if let Some(limit) = self.limit {
            let ax_bytes = *self.ax_bytes.get_or_insert_with(|| self.ax.bytes());
            let total = it_bytes
                .checked_add(ax_bytes)
                .and_then(|t| t.checked_add(self.fixed_bytes))
                .and_then(|t| t.checked_add(self.accum_bytes))
                .and_then(|t| t.checked_add(extra_bytes));
            match total {
                Some(total) if total <= limit => {}
                Some(total) => return Err(Halt::Memory(total)),
                None => return Err(Halt::Memory(usize::MAX)),
            }
        }
        if let Some(b) = &self.pool
            && let Some(outside) = b.pair_base()
        {
            let memory = |e: crate::classify::Error, more: usize| {
                Halt::Memory(match e {
                    crate::classify::Error::Memory { used, .. } => used,
                    _ => more,
                })
            };
            // the baseline the build would give the interner and the axioms now, which
            // counts once what a conversion transferred into it, beside the held bytes
            let live = it_bytes
                .checked_add(it.canon_bytes())
                .and_then(|t| t.checked_add(outside))
                .ok_or(Halt::Memory(usize::MAX))?;
            b.refresh_base(live).map_err(|e| memory(e, live))?;
            // charged and released at once, so the build's peak and the pool's grant
            // keep the bytes, which the held bytes count once they are made
            b.charge_scratch(extra_bytes)
                .map_err(|e| memory(e, extra_bytes))?;
            b.release_scratch(extra_bytes);
        }
        Ok(())
    }
}

struct Norm<'a, 'b> {
    it: &'a mut Interner,
    rb: Option<&'a RoleBox>,
    out: Out,
    budget: Option<&'a mut PairBudget<'b>>,
    stop: &'a dyn Fn() -> bool,
    halt: Option<Halt>,
}

/// Scans a sorted multiset slice of property operands, resolves each distinct operand
/// once into a [`Role`], emits self-pairs once per repeated role and pairwise disjoint
/// pairs over distinct roles, checks the live post-interning memory budget (including
/// temporary pair-building buffers) before growing or reserving, and polls cancellation
/// during operand scanning, before reserve, and throughout pair emission.
#[allow(clippy::too_many_arguments)]
pub(super) fn emit_role_pairs<T: Eq>(
    ps: &[T],
    symmetric: bool,
    it: &mut Interner,
    mut resolve: impl FnMut(&mut Interner, &T) -> Result<Role, Why>,
    out: &mut Vec<(Role, Role)>,
    out_other_bytes: usize,
    mut budget: Option<&mut PairBudget<'_>>,
    stop: &dyn Fn() -> bool,
    halt: &mut Option<Halt>,
) -> Result<(), Why> {
    let mut entries: Vec<(Role, bool)> = Vec::new();
    let mut work = 0usize;
    let mut i = 0usize;
    while i < ps.len() {
        work += 1;
        if work.is_multiple_of(POLL_WORK) && stop() {
            *halt = Some(Halt::Stopped);
            return Err("cancelled");
        }
        let mut j = i + 1;
        while j < ps.len() && ps[j] == ps[i] {
            work += 1;
            if work.is_multiple_of(POLL_WORK) && stop() {
                *halt = Some(Halt::Stopped);
                return Err("cancelled");
            }
            j += 1;
        }
        let r = resolve(it, &ps[i])?;
        if entries.len() == entries.capacity()
            && let Some(b) = budget.as_deref_mut()
        {
            let next_cap = entries.capacity().saturating_mul(2).max(4);
            let extra = out_other_bytes
                .saturating_add(
                    out.capacity()
                        .saturating_mul(std::mem::size_of::<(Role, Role)>()),
                )
                .saturating_add(next_cap.saturating_mul(std::mem::size_of::<(Role, bool)>()));
            if let Err(h) = b.check(it, extra) {
                *halt = Some(h);
                return Err("memory budget exceeded");
            }
        }
        entries.push((r, j - i >= 2));
        i = j;
    }

    if stop() {
        *halt = Some(Halt::Stopped);
        return Err("cancelled");
    }

    entries.sort_unstable_by_key(|&(r, _)| r);
    let mut write = 0usize;
    let mut read = 0usize;
    let mut repeated_count = 0usize;
    while read < entries.len() {
        let r = entries[read].0;
        let mut rep = entries[read].1;
        let mut next = read + 1;
        while next < entries.len() && entries[next].0 == r {
            rep = true;
            next += 1;
        }
        if rep {
            repeated_count += 1;
        }
        entries[write] = (r, rep);
        write += 1;
        read = next;
    }
    entries.truncate(write);

    let d = entries.len();
    let distinct_pairs = if symmetric {
        d.saturating_mul(d.saturating_sub(1))
    } else {
        d.saturating_mul(d.saturating_sub(1)) / 2
    };
    let pair_count = repeated_count.saturating_add(distinct_pairs);

    if stop() {
        *halt = Some(Halt::Stopped);
        return Err("cancelled");
    }

    if let Some(b) = budget {
        let scratch_bytes = entries
            .capacity()
            .saturating_mul(std::mem::size_of::<(Role, bool)>());
        let target_out_cap = out.len().saturating_add(pair_count).max(out.capacity());
        let target_out_bytes = target_out_cap.saturating_mul(std::mem::size_of::<(Role, Role)>());
        let extra = out_other_bytes
            .saturating_add(scratch_bytes)
            .saturating_add(target_out_bytes);
        if let Err(h) = b.check(it, extra) {
            *halt = Some(h);
            return Err("memory budget exceeded");
        }
    }

    out.reserve_exact(pair_count);
    for &(a, rep) in &entries {
        if rep {
            work += 1;
            if work.is_multiple_of(POLL_WORK) && stop() {
                *halt = Some(Halt::Stopped);
                return Err("cancelled");
            }
            out.push((a, a));
        }
    }
    for (idx, &(a, _)) in entries.iter().enumerate() {
        for &(b, _) in &entries[idx + 1..] {
            work += 1;
            if work.is_multiple_of(POLL_WORK) && stop() {
                *halt = Some(Halt::Stopped);
                return Err("cancelled");
            }
            out.push((a, b));
            if symmetric {
                out.push((b, a));
            }
        }
    }
    Ok(())
}

fn role_in(it: &mut Interner, p: &ObjectPropertyExpression) -> Result<Role, Why> {
    let named = p.named();
    if named.as_str() == vocab::OWL_BOTTOM_OBJECT_PROPERTY {
        return Err("the bottom object property");
    }
    let r = it.role(RoleName::Object(named.clone()));
    let i = it.role(RoleName::Inverse(named.clone()));
    Ok(match p {
        ObjectPropertyExpression::Property(_) => r,
        ObjectPropertyExpression::InverseOf(_) => i,
    })
}

fn simple_role_in(
    it: &mut Interner,
    rb: Option<&RoleBox>,
    p: &ObjectPropertyExpression,
) -> Result<Role, Why> {
    if is_top(p) {
        return Err("the top object property where OWL 2 DL needs a simple one");
    }
    let r = role_in(it, p)?;
    match rb {
        Some(rb) if !rb.simple(r) => Err("a role that is not simple where OWL 2 DL needs one"),
        _ => Ok(r),
    }
}

impl Norm<'_, '_> {
    /// The role of an object property expression, with its inverse interned beside it.
    fn role(&mut self, p: &ObjectPropertyExpression) -> Result<Role, Why> {
        role_in(self.it, p)
    }

    /// The role of an expression that OWL 2 DL requires to be simple.
    fn simple_role(&mut self, p: &ObjectPropertyExpression) -> Result<Role, Why> {
        simple_role_in(self.it, self.rb, p)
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

    /// An expression of the EL index, for data restrictions inside a Horn axiom.
    fn el(&mut self, c: &ClassExpression) -> Result<Ex, Why> {
        match class_expression(c, self.it, 0)? {
            (e, None) => Ok(e),
            (_, Some(why)) => Err(why),
        }
    }

    /// Whether the run's checker takes the property of a data restriction.
    fn dt_checker(&self, c: &ClassExpression) -> bool {
        use ClassExpression as C;
        match c {
            C::DataAllValuesFrom(ps, _) if ps.len() == 1 => self.it.dt_checker(&ps[0]),
            C::DataMinCardinality(_, d, _)
            | C::DataMaxCardinality(_, d, _)
            | C::DataExactCardinality(_, d, _) => self.it.dt_checker(d),
            _ => false,
        }
    }

    /// The checker's atom of a universal or cardinality data restriction, in a positive
    /// position or, for a minimum, in a negative one. A universal or a maximum in a
    /// negative position is not Horn, and is left out with its axiom.
    fn dt(&mut self, c: &ClassExpression, positive: bool) -> Result<Ex, Why> {
        use ClassExpression as C;
        let range = |it: &mut Interner, r: &Option<DataRange>| match r {
            Some(r) => it.dt_range(r),
            None => Ok(super::dtcheck::range::Ranges::FULL),
        };
        let e = match c {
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
        };
        Ok(e)
    }

    /// `x` with `x ⊑ c`.
    fn pos(&mut self, c: &ClassExpression, depth: usize) -> Result<Ex, Why> {
        use ClassExpression as C;
        if depth > 256 {
            return Err("class expressions nested too deeply");
        }
        let d = depth + 1;
        Ok(match c {
            C::Class(c) => self.it.class(c),
            C::ObjectIntersectionOf(cs) => {
                let es = cs
                    .iter()
                    .map(|c| self.pos(c, d))
                    .collect::<Result<_, _>>()?;
                self.conj(es)
            }
            C::ObjectUnionOf(cs) => {
                let mut es: Vec<Ex> = cs
                    .iter()
                    .map(|c| self.pos(c, d))
                    .collect::<Result<_, _>>()?;
                if es.contains(&TOP) {
                    return Ok(TOP);
                }
                es.retain(|&e| e != BOTTOM);
                es.sort_unstable();
                es.dedup();
                match es.len() {
                    0 => BOTTOM,
                    1 => es[0],
                    _ => return Err("a disjunction in a positive position"),
                }
            }
            C::ObjectComplementOf(f) => {
                let g = self.neg(f, d)?;
                match g {
                    TOP => BOTTOM,
                    BOTTOM => TOP,
                    _ => {
                        let x = self.it.fresh_class();
                        let both = self.it.conj(x, g);
                        self.out.subs.push((both, BOTTOM));
                        x
                    }
                }
            }
            C::ObjectSomeValuesFrom(p, f) => {
                let r = self.role(p)?;
                let f = self.pos(f, d)?;
                if f == BOTTOM {
                    BOTTOM
                } else {
                    self.it.node(Node::Exist(r, f))
                }
            }
            C::ObjectAllValuesFrom(p, f) => {
                let r = self.role(p)?;
                let f = self.pos(f, d)?;
                if f == TOP {
                    TOP
                } else {
                    self.it.node(Node::Forall(r, f))
                }
            }
            C::ObjectHasSelf(p) => {
                self.simple_role(p)?;
                let r = self.role(&ObjectPropertyExpression::Property(p.named().clone()))?;
                self.it.node(Node::SelfLoop(r))
            }
            C::ObjectMinCardinality(n, p, f) => self.at_least(*n, p, f.as_deref(), d)?,
            C::ObjectMaxCardinality(n, p, f) => self.at_most(*n, p, f.as_deref(), d)?,
            C::ObjectExactCardinality(n, p, f) => {
                let a = self.at_least(*n, p, f.as_deref(), d)?;
                let b = self.at_most(*n, p, f.as_deref(), d)?;
                self.conj(vec![a, b])
            }
            C::ObjectOneOf(is) if is.len() == 1 => self.el(c)?,
            C::ObjectOneOf(_) => {
                return Err("an enumeration of several individuals in a positive position");
            }
            C::ObjectHasValue(p, a) => self.has_value(p, a)?,
            C::DataSomeValuesFrom(..) | C::DataHasValue(..) => self.el(c)?,
            C::DataAllValuesFrom(..)
            | C::DataMinCardinality(..)
            | C::DataMaxCardinality(..)
            | C::DataExactCardinality(..)
                if self.dt_checker(c) =>
            {
                self.dt(c, true)?
            }
            _ => return Err("a data restriction outside OWL 2 EL"),
        })
    }

    /// `∃p.{a}`, with `p` an object property or its inverse.
    fn has_value(&mut self, p: &ObjectPropertyExpression, a: &Individual) -> Result<Ex, Why> {
        let r = self.role(p)?;
        let n = self.el(&ClassExpression::ObjectOneOf(
            std::iter::once(a.clone()).collect(),
        ))?;
        Ok(self.it.node(Node::Exist(r, n)))
    }

    /// Unfolds `≥n p.f`, n ≥ 2, into two existential restrictions with fresh, disjoint
    /// subclasses of `f`, which is Kazakov's Lemma 2 for `≥2 p.f`. This preserves
    /// satisfiability and named-class subsumptions beside individuals in the Horn
    /// fragment, as the direct power `I^κ` preserves every Horn axiom, nominals and EL
    /// data axioms while giving each tuple whose coordinates satisfy `≥2 p.f` in `I` at
    /// least `2^κ` distinct successors, which is `n` or more of them to count and enough
    /// to colour (F24, "The Horn rules with individuals", roadmap item 867). The
    /// ontology with `≥2 p.f` in place of `≥n p.f` is therefore one with the same
    /// consequences, and the unfolding needs no bound on `n`.
    fn at_least(
        &mut self,
        n: u32,
        p: &ObjectPropertyExpression,
        f: Option<&ClassExpression>,
        d: usize,
    ) -> Result<Ex, Why> {
        if n == 0 {
            return Ok(TOP);
        }
        let r = if n == 1 {
            self.role(p)?
        } else {
            self.simple_role(p)?
        };
        let f = match f {
            Some(f) => self.pos(f, d)?,
            None => TOP,
        };
        if f == BOTTOM {
            return Ok(BOTTOM);
        }
        if n == 1 {
            return Ok(self.it.node(Node::Exist(r, f)));
        }
        // two distinct successors: fresh, disjoint subclasses of the filler
        let mut parts = Vec::with_capacity(AT_LEAST_WITNESSES as usize);
        let mut fresh = Vec::with_capacity(AT_LEAST_WITNESSES as usize);
        for _ in 0..AT_LEAST_WITNESSES {
            let b = self.it.fresh_class();
            if f != TOP {
                self.out.subs.push((b, f));
            }
            fresh.push(b);
            parts.push(self.it.node(Node::Exist(r, b)));
        }
        fresh.sort_unstable();
        self.out.disjoint.push(fresh);
        Ok(self.conj(parts))
    }

    fn at_most(
        &mut self,
        n: u32,
        p: &ObjectPropertyExpression,
        f: Option<&ClassExpression>,
        d: usize,
    ) -> Result<Ex, Why> {
        let r = self.simple_role(p)?;
        let g = match f {
            Some(f) => self.neg(f, d)?,
            None => TOP,
        };
        if g == BOTTOM {
            return Ok(TOP);
        }
        match n {
            0 => {
                // ≤0 r.F is ¬∃r.F
                let x = self.it.fresh_class();
                let e = self.it.node(Node::Exist(r, g));
                let both = self.it.conj(x, e);
                self.out.subs.push((both, BOTTOM));
                Ok(x)
            }
            1 => {
                self.out.premises.push(g);
                Ok(self.it.node(Node::AtMost1(r, g)))
            }
            _ => Err("a maximum cardinality above one in a positive position"),
        }
    }

    /// `y` with `c ⊑ y`.
    fn neg(&mut self, c: &ClassExpression, depth: usize) -> Result<Ex, Why> {
        use ClassExpression as C;
        if depth > 256 {
            return Err("class expressions nested too deeply");
        }
        let d = depth + 1;
        Ok(match c {
            C::Class(c) => self.it.class(c),
            C::ObjectIntersectionOf(cs) => {
                let es = cs
                    .iter()
                    .map(|c| self.neg(c, d))
                    .collect::<Result<_, _>>()?;
                self.conj(es)
            }
            C::ObjectUnionOf(cs) => {
                let mut es: Vec<Ex> = cs
                    .iter()
                    .map(|c| self.neg(c, d))
                    .collect::<Result<_, _>>()?;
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
                        let x = self.it.fresh_class();
                        for e in es {
                            self.out.subs.push((e, x));
                        }
                        x
                    }
                }
            }
            C::ObjectSomeValuesFrom(p, f) => {
                let r = self.role(p)?;
                let g = self.neg(f, d)?;
                if g == BOTTOM {
                    BOTTOM
                } else {
                    self.it.node(Node::Exist(r, g))
                }
            }
            C::ObjectMinCardinality(0, ..) => TOP,
            C::ObjectMinCardinality(1, p, f) => {
                let r = self.role(p)?;
                let g = match f {
                    Some(f) => self.neg(f, d)?,
                    None => TOP,
                };
                if g == BOTTOM {
                    BOTTOM
                } else {
                    self.it.node(Node::Exist(r, g))
                }
            }
            C::ObjectHasSelf(p) => {
                self.simple_role(p)?;
                let r = self.role(&ObjectPropertyExpression::Property(p.named().clone()))?;
                self.it.node(Node::SelfLoop(r))
            }
            C::ObjectOneOf(is) if is.len() == 1 => self.el(c)?,
            C::ObjectOneOf(is) => {
                // the union of the singletons: a fresh class above each of them
                let x = self.it.fresh_class();
                for a in is {
                    let n = self.el(&C::ObjectOneOf(std::iter::once(a.clone()).collect()))?;
                    self.out.subs.push((n, x));
                }
                x
            }
            C::ObjectHasValue(p, a) => self.has_value(p, a)?,
            C::DataSomeValuesFrom(..) | C::DataHasValue(..) => self.el(c)?,
            C::DataMinCardinality(..) if self.dt_checker(c) => self.dt(c, false)?,
            C::DataAllValuesFrom(..)
            | C::DataMinCardinality(..)
            | C::DataMaxCardinality(..)
            | C::DataExactCardinality(..) => return Err("a data restriction outside OWL 2 EL"),
            _ => return Err("a class expression that is not Horn in a negative position"),
        })
    }

    /// `⊓lhs ⊑ ⊔rhs`, Horn once the duals of what cannot stand on its side have moved.
    fn sub(&mut self, lhs: Vec<ClassExpression>, rhs: Vec<ClassExpression>) -> Result<(), Why> {
        use ClassExpression as C;
        let mut left: Vec<ClassExpression> = Vec::new();
        let mut right: Vec<ClassExpression> = Vec::new();
        let mut todo_l = lhs;
        let mut todo_r = rhs;
        let mut steps = 0usize;
        while !todo_l.is_empty() || !todo_r.is_empty() {
            steps += 1;
            if steps > 4096 {
                return Err("class expressions nested too deeply");
            }
            if let Some(c) = todo_l.pop() {
                match c {
                    C::ObjectIntersectionOf(cs) => todo_l.extend(cs),
                    C::ObjectComplementOf(f) => todo_r.push(*f),
                    C::ObjectAllValuesFrom(p, f) => todo_r.push(C::ObjectSomeValuesFrom(
                        p,
                        Box::new(C::ObjectComplementOf(f)),
                    )),
                    C::ObjectMaxCardinality(n, p, f) => {
                        let Some(m) = n.checked_add(1) else {
                            return Err("a cardinality too large");
                        };
                        todo_r.push(C::ObjectMinCardinality(m, p, f))
                    }
                    C::ObjectMinCardinality(n, p, f) if n >= 2 => {
                        todo_r.push(C::ObjectMaxCardinality(n - 1, p, f))
                    }
                    C::Class(ref k) if k.as_str() == vocab::OWL_THING => {}
                    c => left.push(c),
                }
                continue;
            }
            if let Some(c) = todo_r.pop() {
                match c {
                    C::ObjectUnionOf(cs) => todo_r.extend(cs),
                    C::ObjectComplementOf(f) => todo_l.push(*f),
                    C::Class(ref k) if k.as_str() == vocab::OWL_NOTHING => {}
                    c => right.push(c),
                }
            }
        }
        let y = {
            let es = left
                .iter()
                .map(|c| self.neg(c, 0))
                .collect::<Result<Vec<_>, _>>()?;
            self.conj(es)
        };
        let mut xs = right
            .iter()
            .map(|c| self.pos(c, 0))
            .collect::<Result<Vec<_>, _>>()?;
        if xs.contains(&TOP) || y == BOTTOM {
            return Ok(());
        }
        xs.retain(|&x| x != BOTTOM);
        xs.sort_unstable();
        xs.dedup();
        let x = match xs.len() {
            0 => BOTTOM,
            1 => xs[0],
            _ => return Err("a disjunction in a positive position"),
        };
        if x != y {
            self.out.subs.push((y, x));
        }
        Ok(())
    }

    /// Whether an axiom is a role axiom that needs no simple roles.
    fn is_role_axiom(ax: &AxiomKind) -> bool {
        use AxiomKind as K;
        matches!(
            ax,
            K::SubObjectPropertyOf(..)
                | K::EquivalentObjectProperties(_)
                | K::InverseObjectProperties(..)
                | K::SymmetricObjectProperty(_)
                | K::TransitiveObjectProperty(_)
                | K::ReflexiveObjectProperty(_)
        )
    }

    /// A role axiom of [`Norm::is_role_axiom`]. An inclusion under the top property is a
    /// tautology and is taken as nothing, and the top property elsewhere in a role axiom
    /// stays out: a chain through it is partial (roadmap item 663), and its inverse,
    /// transitivity, symmetry and reflexivity hold already.
    fn role_axiom(&mut self, ax: &AxiomKind) -> Result<(), Why> {
        use AxiomKind as K;
        match ax {
            K::SubObjectPropertyOf(_, s) if is_top(s) => return Ok(()),
            K::SubObjectPropertyOf(SubObjectPropertyExpression::Expression(p), s) => {
                let (r, s) = (self.role(p)?, self.role(s)?);
                self.out.role_subs.push((r, s));
            }
            K::SubObjectPropertyOf(SubObjectPropertyExpression::Chain(ps), _)
                if ps.iter().any(is_top) =>
            {
                return Err("a property chain through the top property");
            }
            K::EquivalentObjectProperties(ps) if ps.iter().any(is_top) => {
                return Err("the top property in a property equivalence");
            }
            K::InverseObjectProperties(p, q) if is_top(p) || is_top(q) => {
                return Err("the top property in an inverse property axiom");
            }
            K::SymmetricObjectProperty(p)
            | K::TransitiveObjectProperty(p)
            | K::ReflexiveObjectProperty(p)
                if is_top(p) =>
            {
                return Err("a characteristic the top property has already");
            }
            K::SubObjectPropertyOf(SubObjectPropertyExpression::Chain(ps), s) => {
                let s = self.role(s)?;
                let rs = ps
                    .iter()
                    .map(|p| self.role(p))
                    .collect::<Result<Vec<_>, _>>()?;
                match rs.len() {
                    0 => {}
                    1 => self.out.role_subs.push((rs[0], s)),
                    _ => self.out.chains.push((rs, s)),
                }
            }
            K::EquivalentObjectProperties(ps) => {
                let rs = ps
                    .iter()
                    .map(|p| self.role(p))
                    .collect::<Result<Vec<_>, _>>()?;
                for w in 0..rs.len() {
                    self.out.role_subs.push((rs[w], rs[(w + 1) % rs.len()]));
                }
            }
            K::InverseObjectProperties(p, q) => {
                // p is q⁻, both ways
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
                self.out.chains.push((vec![r, r], r));
            }
            K::ReflexiveObjectProperty(p) => {
                let r = self.role(&ObjectPropertyExpression::Property(p.named().clone()))?;
                self.out.reflexive.push(r);
            }
            _ => return Err("not a role axiom"),
        }
        Ok(())
    }

    /// A class axiom or a role axiom that needs simple roles.
    fn axiom(&mut self, ax: &AxiomKind) -> Result<(), Why> {
        use AxiomKind as K;
        use ClassExpression as C;
        let one = |a: &Individual| C::ObjectOneOf(std::iter::once(a.clone()).collect());
        match ax {
            K::SubClassOf(c, d) => self.sub(vec![c.clone()], vec![d.clone()]),
            // the data axioms of a checker component that are outside OWL 2 EL, for a
            // range or a literal of a DL datatype, as the EL normalization takes the
            // others (F24, "The EL and Horn tiers")
            K::DataPropertyRange(d, r) if self.it.dt_checker(d) => {
                let x = self.it.dt_range(r)?;
                let r = self.it.role(RoleName::Data(d.clone()));
                self.out.dt_ranges.push((r, x));
                Ok(())
            }
            // the pairs of a disjointness of checker properties, which the pre-pass puts
            // in one component; one with the top or bottom data property, which have no
            // component, is left out
            K::DisjointDataProperties(ps) => {
                // Verify every distinct property is in a checker component (polling stop
                // during long duplicate runs) before interning any role.
                let slice = ps.as_slice();
                let mut work = 0usize;
                let mut i = 0usize;
                while i < slice.len() {
                    work += 1;
                    if work.is_multiple_of(POLL_WORK) && (self.stop)() {
                        self.halt = Some(Halt::Stopped);
                        return Err("cancelled");
                    }
                    if !self.it.dt_checker(&slice[i]) {
                        return Err("an axiom the Horn rules do not take");
                    }
                    let mut j = i + 1;
                    while j < slice.len() && slice[j] == slice[i] {
                        work += 1;
                        if work.is_multiple_of(POLL_WORK) && (self.stop)() {
                            self.halt = Some(Halt::Stopped);
                            return Err("cancelled");
                        }
                        j += 1;
                    }
                    i = j;
                }
                let other_bytes = self
                    .out
                    .bytes()
                    .saturating_sub(self.out.dt_disjoint.capacity() * 8);
                emit_role_pairs(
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
            // a definition outside OWL 2 EL makes every property it is used on a checker
            // property, whose atoms read it in place of its datatype, so the run takes it
            // when the checker converts it. Another definition of the same datatype, which
            // the atoms do not read, and one of a reserved name stay out.
            K::DatatypeDefinition(d, r)
                if !vocab::is_reserved(d.as_str())
                    && self.it.dt_run.as_ref().is_some_and(|run| {
                        run.defs.map().get(d).map(std::sync::Arc::as_ref) == Some(r)
                    }) =>
            {
                self.it.dt_range(&DataRange::Datatype(d.clone()))?;
                Ok(())
            }
            K::FunctionalDataProperty(d) if self.it.dt_checker(d) => {
                let r = self.it.role(RoleName::Data(d.clone()));
                self.out.functional.push(r);
                Ok(())
            }
            K::DataPropertyAssertion(d, a, v) | K::NegativeDataPropertyAssertion(d, a, v)
                if self.it.dt_checker(d) =>
            {
                let positive = matches!(ax, K::DataPropertyAssertion(..));
                let x = self.it.dt_literal(v)?;
                // ¬d(a, v) is `{a} ⊑ ∀d.¬{v}`, which is `{a} ⊑ ≤ 0 d.{v}`
                let e = self
                    .it
                    .dt_node(d, positive, if positive { 1 } else { 0 }, x);
                let a = self.it.individual(a);
                self.out.individuals.push(a);
                self.out.subs.push((a, e));
                Ok(())
            }
            // the assertions with a Horn class expression or an inverse property, as the
            // class axioms they are: `{a} ⊑ C`, `{a} ⊑ ∃p.{b}` and `{a} ⊓ ∃p.{b} ⊑ ⊥`
            K::ClassAssertion(c, a) => self.sub(vec![one(a)], vec![c.clone()]),
            K::ObjectPropertyAssertion(p, a, b) => {
                self.sub(vec![one(a)], vec![C::ObjectHasValue(p.clone(), b.clone())])
            }
            K::NegativeObjectPropertyAssertion(p, a, b) => self.sub(
                vec![one(a), C::ObjectHasValue(p.clone(), b.clone())],
                vec![],
            ),
            K::EquivalentClasses(cs) => {
                let cs: Vec<&ClassExpression> = cs.iter().collect();
                for w in 0..cs.len() {
                    let next = cs[(w + 1) % cs.len()];
                    if cs[w] != next {
                        self.sub(vec![cs[w].clone()], vec![next.clone()])?;
                    }
                }
                Ok(())
            }
            K::DisjointClasses(cs) => {
                let (unique, repeated) = super::dl::split_multiset(cs);
                for &r in &repeated {
                    self.empty(r)?;
                }
                if unique.len() >= 2 {
                    self.disjoint_distinct(&unique)?;
                }
                Ok(())
            }
            K::DisjointUnion(c, ds) => {
                let (unique, repeated) = super::dl::split_multiset(ds);
                let c = C::Class(c.clone());
                self.sub(
                    vec![c.clone()],
                    unique.iter().map(|d| (*d).clone()).collect(),
                )?;
                for &d in &unique {
                    self.sub(vec![d.clone()], vec![c.clone()])?;
                }
                for &r in &repeated {
                    self.empty(r)?;
                }
                if unique.len() >= 2 {
                    self.disjoint_distinct(&unique)?;
                }
                Ok(())
            }
            K::ObjectPropertyDomain(p, c) => self.sub(
                vec![C::ObjectSomeValuesFrom(
                    p.clone(),
                    Box::new(C::Class(Class::thing())),
                )],
                vec![c.clone()],
            ),
            K::ObjectPropertyRange(p, c) => {
                let r = self.role(p)?;
                let c = self.pos(c, 0)?;
                if c != TOP {
                    self.out.ranges.push((r, c));
                }
                Ok(())
            }
            K::DataPropertyDomain(d, c) => self.sub(
                vec![C::DataSomeValuesFrom(
                    vec![d.clone()],
                    DataRange::Datatype(Datatype::new(vocab::RDFS_LITERAL)),
                )],
                vec![c.clone()],
            ),
            K::FunctionalObjectProperty(p) => {
                let r = self.simple_role(p)?;
                let e = self.it.node(Node::AtMost1(r, TOP));
                self.out.premises.push(TOP);
                self.out.subs.push((TOP, e));
                Ok(())
            }
            K::InverseFunctionalObjectProperty(p) => {
                let r = self.simple_role(&p.inverse())?;
                let e = self.it.node(Node::AtMost1(r, TOP));
                self.out.premises.push(TOP);
                self.out.subs.push((TOP, e));
                Ok(())
            }
            K::IrreflexiveObjectProperty(p) => {
                self.simple_role(p)?;
                let r = self.role(&ObjectPropertyExpression::Property(p.named().clone()))?;
                let e = self.it.node(Node::SelfLoop(r));
                self.out.subs.push((e, BOTTOM));
                Ok(())
            }
            K::AsymmetricObjectProperty(p) => {
                let r = self.simple_role(p)?;
                let i = self.simple_role(&p.inverse())?;
                self.out.clash.push((r, i));
                self.out.clash.push((i, r));
                Ok(())
            }
            K::DisjointObjectProperties(ps) => {
                let rb = self.rb;
                let other_bytes = self
                    .out
                    .bytes()
                    .saturating_sub(self.out.clash.capacity() * 8);
                emit_role_pairs(
                    ps.as_slice(),
                    true,
                    self.it,
                    |it, p| simple_role_in(it, rb, p),
                    &mut self.out.clash,
                    other_bytes,
                    self.budget.as_deref_mut(),
                    self.stop,
                    &mut self.halt,
                )
            }
            _ => Err("an axiom the Horn rules do not take"),
        }
    }

    /// `c ⊑ ⊥`, using `neg` directly when it succeeds so wide shallow conjunctions do not
    /// hit `sub`'s flattening step cap, and falling back to `sub` for expressions that
    /// need polarity transfer (such as complements).
    fn empty(&mut self, c: &ClassExpression) -> Result<(), Why> {
        let subs_len = self.out.subs.len();
        match self.neg(c, 0) {
            Ok(e) => {
                if e != BOTTOM {
                    self.out.subs.push((e, BOTTOM));
                }
                Ok(())
            }
            Err(err) => {
                self.out.subs.truncate(subs_len);
                if self.it.dt_stopped() || self.it.ranges.check().is_err() {
                    return Err(err);
                }
                self.sub(vec![c.clone()], vec![])
            }
        }
    }

    /// Pairwise disjointness over distinct surviving operands.
    fn disjoint_distinct(&mut self, unique: &[&ClassExpression]) -> Result<(), Why> {
        // operands with a negative form make one disjointness set
        let subs_len = self.out.subs.len();
        match unique
            .iter()
            .map(|c| self.neg(c, 0))
            .collect::<Result<Vec<_>, _>>()
        {
            Ok(mut es) => {
                es.sort_unstable();
                let mut last_empty = None;
                for w in es.windows(2) {
                    if w[0] == w[1] && w[0] != BOTTOM && last_empty != Some(w[0]) {
                        self.out.subs.push((w[0], BOTTOM));
                        last_empty = Some(w[0]);
                    }
                }
                es.dedup();
                es.retain(|&e| e != BOTTOM);
                if es.len() >= 2 {
                    self.out.disjoint.push(es);
                }
                return Ok(());
            }
            Err(err) => {
                self.out.subs.truncate(subs_len);
                if self.it.dt_stopped() || self.it.ranges.check().is_err() {
                    return Err(err);
                }
            }
        }
        let mut work = 0usize;
        for i in 0..unique.len() {
            for j in i + 1..unique.len() {
                work += 1;
                if work.is_multiple_of(POLL_WORK) && (self.stop)() {
                    self.halt = Some(Halt::Stopped);
                    return Err("cancelled");
                }
                self.sub(vec![unique[i].clone(), unique[j].clone()], vec![])?;
            }
        }
        Ok(())
    }
}

/// Whether the expression is the top object property or its inverse.
fn is_top(p: &ObjectPropertyExpression) -> bool {
    p.named().as_str() == vocab::OWL_TOP_OBJECT_PROPERTY
}

/// Normalizes the axioms outside OWL 2 EL that the Horn rules can take, after the EL
/// axioms are in `ax`. The answer says which were taken. Nothing is taken when the role
/// inclusions are not regular, their automata are too large or no axiom is Horn, and
/// then `ax` is as it was, the interner aside. The closure of the roles counts against
/// `limit` and polls `stop`, as the index's does.
pub fn normalize(
    axioms: &[&AxiomKind],
    it: &mut Interner,
    ax: &mut Axioms,
    limit: Option<usize>,
    stop: &dyn Fn() -> bool,
) -> Result<Vec<bool>, Halt> {
    let mut taken = vec![false; axioms.len()];
    let mut h = HornAx::default();
    // every object property has its inverse
    let named: Vec<ObjectProperty> = it
        .roles
        .iter()
        .filter_map(|n| match n {
            RoleName::Object(p) => Some(p.clone()),
            _ => None,
        })
        .collect();
    for p in named {
        it.role(RoleName::Inverse(p));
    }
    // the role axioms first, so that the role box is whole before the class axioms ask
    // which roles are simple
    let mut roles = Out::default();
    let mut role_taken = Vec::new();
    for (i, k) in axioms.iter().enumerate() {
        if !Norm::is_role_axiom(k) {
            continue;
        }
        let scope = Scope::Horn(it.scope_axiom(k));
        it.begin_scope(scope);
        let mut n = Norm {
            it,
            rb: None,
            out: Out::default(),
            budget: None,
            stop,
            halt: None,
        };
        let accepted = n.role_axiom(k).is_ok();
        let halted = n.halt;
        n.it.end_scope();
        if let Some(h) = halted {
            return Err(h);
        }
        if accepted {
            let o = n.out;
            roles.role_subs.extend(o.role_subs);
            roles.chains.extend(o.chains);
            roles.reflexive.extend(o.reflexive);
            role_taken.push(i);
        }
    }
    let mut role_subs: Vec<(Role, Role)> = ax.role_subs.clone();
    role_subs.extend(roles.role_subs.iter().copied());
    // the universal role is its own inverse, also when a class expression here is the
    // first to name it, since the role box is built before the class axioms
    let names_top = it
        .role_id(&RoleName::Object(ObjectProperty::top()))
        .is_some()
        || axioms.iter().any(|k| {
            Axiom::from((*k).clone()).signature().iter().any(|e| {
                matches!(e, Entity::ObjectProperty(p) if p.as_str() == vocab::OWL_TOP_OBJECT_PROPERTY)
            })
        });
    if names_top {
        let t = it.role(RoleName::Object(ObjectProperty::top()));
        let ti = it.role(RoleName::Inverse(ObjectProperty::top()));
        role_subs.push((t, ti));
        role_subs.push((ti, t));
    }
    let inv = inverses(it);
    let mirror = |subs: &mut Vec<(Role, Role)>| {
        let n = subs.len();
        for k in 0..n {
            let (r, s) = subs[k];
            if let (Some(&a), Some(&b)) = (inv.get(r as usize), inv.get(s as usize))
                && a != NO_ROLE
                && b != NO_ROLE
            {
                subs.push((a, b));
            }
        }
        subs.sort_unstable();
        subs.dedup();
    };
    mirror(&mut role_subs);
    let mut chains = ax.chains.clone();
    chains.extend(roles.chains.iter().cloned());
    let mut rb = RoleBox::new(it, &role_subs, &chains, limit, stop)?;
    let nonsimple: Vec<Role> = (0..rb.simple.len() as Role)
        .filter(|&r| !rb.simple(r))
        .collect();
    for r in nonsimple {
        if rb.auto(r, &mut Vec::new()).is_none() {
            return Ok(vec![false; axioms.len()]);
        }
    }
    for i in role_taken {
        taken[i] = true;
    }
    roles.role_subs = role_subs;
    // the class axioms and the role axioms that need simple roles, which go to `ax` only
    // once one is taken
    let mut class_out: Vec<Out> = Vec::new();
    let mut budget = PairBudget::new(limit, ax).pooled(it);
    if budget.is_bounded() {
        budget.add_accum(roles.bytes());
    }
    for (i, k) in axioms.iter().enumerate() {
        if taken[i] || Norm::is_role_axiom(k) {
            continue;
        }
        // the fresh classes of an axiom are those of its last run (roadmap item 753)
        let scope = Scope::Horn(it.scope_axiom(k));
        it.begin_scope(scope);
        let mut n = Norm {
            it,
            rb: Some(&rb),
            out: Out::default(),
            budget: Some(&mut budget),
            stop,
            halt: None,
        };
        let accepted = n.axiom(k).is_ok();
        let halted = n.halt;
        n.it.end_scope();
        if let Some(h) = halted {
            return Err(h);
        }
        n.it.ranges.check_halt()?;
        if n.it.dt_stopped() {
            return Err(Halt::Stopped);
        }
        if accepted {
            let out = n.out;
            if budget.is_bounded() {
                budget.add_accum(out.bytes());
            }
            class_out.push(out);
            taken[i] = true;
        }
    }
    if !taken.contains(&true) {
        return Ok(taken);
    }
    let clash_sources = class_out.iter().filter(|o| !o.clash.is_empty()).count();
    let total_clash: usize = class_out.iter().map(|o| o.clash.len()).sum();
    let dt_sources = class_out
        .iter()
        .filter(|o| !o.dt_disjoint.is_empty())
        .count();
    let total_dt_disjoint: usize = class_out.iter().map(|o| o.dt_disjoint.len()).sum();
    let pair_size = std::mem::size_of::<(Role, Role)>();
    let clash_extra = if clash_sources > 1 {
        total_clash.saturating_mul(pair_size)
    } else {
        0
    };
    let dt_needs_reserve = total_dt_disjoint > 0
        && (dt_sources > 1 || !ax.dt_disjoint.is_empty() || ax.dt_disjoint.capacity() > 0);
    let dt_extra = if dt_needs_reserve {
        let needed = ax.dt_disjoint.len().saturating_add(total_dt_disjoint);
        if needed > ax.dt_disjoint.capacity() {
            needed
                .saturating_sub(ax.dt_disjoint.capacity())
                .saturating_mul(pair_size)
        } else {
            0
        }
    } else {
        0
    };
    if clash_extra > 0 || dt_extra > 0 {
        budget.check(it, clash_extra.saturating_add(dt_extra))?;
    }
    ax.role_subs.clear();
    if clash_sources > 1 {
        h.clash.reserve_exact(total_clash);
    }
    if dt_needs_reserve {
        ax.dt_disjoint.reserve_exact(total_dt_disjoint);
    }
    for o in class_out {
        o.commit(ax, &mut h);
    }
    roles.commit(ax, &mut h);
    // a domain of r is a range of r⁻, which the successors of r⁻ take at once
    let inv = inverses(it);
    let domains: Vec<(Role, Ex)> = ax
        .subs
        .iter()
        .filter_map(|&(a, c)| match it.nodes[a as usize] {
            Node::Exist(r, TOP) => Some((inv[r as usize], c)).filter(|&(i, _)| i != NO_ROLE),
            _ => None,
        })
        .collect();
    ax.ranges.extend(domains);
    // a range of a role that a chain reaches holds along the chain's paths too, unless the
    // ranges of the links that end every such path give it already (roadmap item 693)
    let mut ranges: Vec<(Role, Ex)> = ax
        .ranges
        .iter()
        .copied()
        .filter(|&(r, _)| !rb.simple(r))
        .collect();
    // a range told twice, such as a range of r and a domain of r⁻, is one universal
    ranges.sort_unstable();
    ranges.dedup();
    let mode = range_universals();
    let tops: Vec<Role> = [
        RoleName::Object(ObjectProperty::top()),
        RoleName::Inverse(ObjectProperty::top()),
    ]
    .iter()
    .filter_map(|n| it.role_id(n))
    .collect();
    // the roles with each told range, so that a label's test reads only those of its filler
    let mut by_filler: FxHashMap<Ex, Vec<Role>> = FxHashMap::default();
    for &(l, c) in &ax.ranges {
        by_filler.entry(c).or_default().push(l);
    }
    let mut labels: FxHashMap<Role, Option<Vec<Role>>> = FxHashMap::default();
    for (i, (r, c)) in ranges.into_iter().enumerate() {
        if i % 64 == 63 && stop() {
            return Err(Halt::Stopped);
        }
        let skip = match mode {
            RangeUniversals::Covered if c != TOP => {
                let told = by_filler.get(&c).map_or(&[][..], |v| v.as_slice());
                ends_in_range(&mut rb, &mut labels, told, &tops, r, limit, stop)?
            }
            RangeUniversals::Covered => false,
            #[cfg(test)]
            RangeUniversals::Keep => false,
            #[cfg(test)]
            RangeUniversals::Drop => true,
        };
        if skip {
            h.ranges_covered += 1;
            continue;
        }
        let e = it.node(Node::Forall(r, c));
        ax.subs.push((TOP, e));
    }
    h.taken = taken.iter().filter(|t| **t).count();
    h.autos = std::mem::take(&mut rb.autos);
    ax.horn = Some(Box::new(h));
    Ok(taken)
}

#[cfg(test)]
mod reduction_tests {
    use super::*;

    /// The reading of the final labels stops when the run stops, also after its last scan,
    /// and refuses scratch past the limit.
    #[test]
    fn final_labels_poll_and_count() {
        let a = Nfa {
            states: 2,
            start: 0,
            end: 1,
            trans: (0..(4 * POLL_WORK as Role))
                .map(|l| (0, Some(l), 1))
                .collect(),
        };
        assert_eq!(a.final_labels(None, &|| true), Err(Halt::Stopped));
        assert!(matches!(
            a.final_labels(Some(1000), &|| false),
            Err(Halt::Memory(_))
        ));
        // a stop that comes only after the twelve polls of the scans still ends the reading
        let calls = std::cell::Cell::new(0usize);
        let late = || {
            calls.set(calls.get() + 1);
            calls.get() > 12
        };
        assert_eq!(a.final_labels(None, &late), Err(Halt::Stopped));
        assert_eq!(
            a.final_labels(None, &|| false).unwrap().map(|v| v.len()),
            Some(4 * POLL_WORK)
        );
    }

    /// The match of cached labels against the told properties stops when the run stops.
    #[test]
    fn ends_in_range_polls_over_cached_labels() {
        let it = Interner::new();
        let mut rb = RoleBox::new(&it, &[], &[], None, &|| false).unwrap();
        let n = 400 as Role;
        let mut labels = FxHashMap::default();
        labels.insert(n * 2, Some((0..n).collect::<Vec<Role>>()));
        // every label is told, found after the told properties that no label is
        let told: Vec<Role> = (n..2 * n).chain(0..n).collect();
        let go = ends_in_range(&mut rb, &mut labels, &told, &[], n * 2, None, &|| false);
        assert_eq!(go, Ok(true));
        let halt = ends_in_range(&mut rb, &mut labels, &told, &[], n * 2, None, &|| true);
        assert_eq!(halt, Err(Halt::Stopped));
        // one label found after many told properties, with a stop that comes only after
        // the first poll
        let one = POLL_WORK as Role + 3;
        labels.insert(one + 1, Some(vec![one]));
        let told: Vec<Role> = (0..=one).collect();
        let calls = std::cell::Cell::new(0usize);
        let late = || {
            calls.set(calls.get() + 1);
            calls.get() > 1
        };
        let halt = ends_in_range(&mut rb, &mut labels, &told, &[], one + 1, None, &late);
        assert_eq!(halt, Err(Halt::Stopped));
    }

    /// The labels into final states read from the automaton equal those of its closure
    /// over the ε-transitions, on the automata of random role boxes.
    #[test]
    fn final_labels_match_the_closure() {
        let mut seed = 693u64;
        let mut next = |m: u32| {
            seed = seed
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            ((seed >> 33) % m as u64) as u32
        };
        for _ in 0..2000 {
            let states = 2 + next(7);
            let mut a = Nfa {
                states,
                start: 0,
                end: 1 + next(states - 1),
                trans: Vec::new(),
            };
            for _ in 0..next(14) {
                let l = if next(3) == 0 { None } else { Some(next(4)) };
                a.trans.push((next(states), l, next(states)));
            }
            let e = a.eps_free();
            let want = if e.finals[e.start as usize] {
                None
            } else {
                let mut ls: Vec<Role> = e
                    .trans
                    .iter()
                    .filter(|t| e.finals[t.2 as usize])
                    .map(|t| t.1)
                    .collect();
                ls.sort_unstable();
                ls.dedup();
                Some(ls)
            };
            assert_eq!(a.final_labels(None, &|| false).unwrap(), want, "{a:?}");
        }
    }

    fn auto(states: u32, finals: &[u32], trans: &[(u32, Role, u32)]) -> EpsFree {
        let mut a = EpsFree {
            states,
            start: 0,
            finals: (0..states).map(|s| finals.contains(&s)).collect(),
            trans: trans.to_vec(),
            ..EpsFree::default()
        };
        a.trans.sort_unstable();
        a.mark();
        a
    }

    /// The words of at most `len` roles out of `0..roles` that the automaton accepts.
    fn words(a: &EpsFree, roles: Role, len: usize) -> BTreeSet<Vec<Role>> {
        let mut out = BTreeSet::new();
        let mut at: Vec<(Vec<Role>, BTreeSet<u32>)> = vec![(Vec::new(), [a.start].into())];
        for _ in 0..=len {
            let mut next = Vec::new();
            for (w, states) in at {
                if states.iter().any(|&s| a.finals[s as usize]) {
                    out.insert(w.clone());
                }
                for l in 0..roles {
                    let to: BTreeSet<u32> = a
                        .trans
                        .iter()
                        .filter(|t| states.contains(&t.0) && t.1 == l)
                        .map(|t| t.2)
                        .collect();
                    if !to.is_empty() {
                        let mut w = w.clone();
                        w.push(l);
                        next.push((w, to));
                    }
                }
            }
            at = next;
        }
        out
    }

    /// The words that some word of `ws` covers, role by role, by a role above.
    fn under(ws: &BTreeSet<Vec<Role>>, w: &[Role], sub: &dyn Fn(Role, Role) -> bool) -> bool {
        ws.iter()
            .any(|v| v.len() == w.len() && w.iter().zip(v).all(|(&x, &y)| sub(x, y)))
    }

    #[test]
    fn states_that_are_final_alike_with_the_same_transitions_merge() {
        // the shape of a transitive role's automaton after the ε-closure: two final
        // states that both loop into the first
        let mut a = auto(3, &[1, 2], &[(0, 0, 1), (0, 0, 2), (1, 0, 2), (2, 0, 2)]);
        let before = words(&a, 1, 5);
        a.reduce(false, &|r, s| r == s, 1);
        assert_eq!(a.states, 2);
        assert_eq!(a.trans, vec![(0, 0, 1), (1, 0, 1)]);
        assert_eq!(a.finals, vec![false, true]);
        assert_eq!(
            (a.entered.clone(), a.left.clone()),
            (vec![false, true], vec![true, true])
        );
        assert_eq!(words(&a, 1, 5), before);
    }

    #[test]
    fn a_state_that_differs_only_later_does_not_merge() {
        // 1 and 2 are final alike, but 2 goes on by another role
        let mut a = auto(
            4,
            &[3],
            &[(0, 0, 1), (0, 0, 2), (1, 0, 3), (2, 0, 3), (2, 1, 3)],
        );
        let same = a.clone();
        a.reduce(false, &|r, s| r == s, 1);
        assert_eq!(a, same);
    }

    #[test]
    fn a_transition_under_another_to_the_same_state_goes() {
        // role 1 is under role 0, and roles 2 and 3 are equivalent
        let sub = |r: Role, s: Role| r == s || (r, s) == (1, 0) || (r.min(s), r.max(s)) == (2, 3);
        let mut a = auto(
            3,
            &[2],
            &[(0, 0, 1), (0, 1, 1), (0, 1, 2), (1, 2, 2), (1, 3, 2)],
        );
        a.reduce(true, &sub, 1);
        // the transition by 1 to another state stays, and of the equivalent roles the
        // lower one
        assert_eq!(a.trans, vec![(0, 0, 1), (0, 1, 2), (1, 2, 2)]);
    }

    #[test]
    fn a_dropped_transition_lets_states_merge() {
        // without the transition by the subrole, 1 and 2 are alike
        let sub = |r: Role, s: Role| r == s || (r, s) == (1, 0);
        let mut a = auto(
            4,
            &[3],
            &[(0, 0, 1), (0, 0, 2), (1, 0, 3), (2, 0, 3), (2, 1, 3)],
        );
        a.reduce(true, &sub, 1);
        assert_eq!(a.states, 3);
        assert_eq!(a.trans, vec![(0, 0, 1), (1, 0, 2)]);
    }

    #[test]
    fn pruning_drops_dead_roles_and_what_only_they_reach() {
        // 0 -0-> 1 -0-> 3 is alive, 0 -1-> 2 -0-> 3 goes with the dead role 1, and
        // 1 -0-> 4 leads to no final state
        let mut a = auto(
            5,
            &[3],
            &[(0, 0, 1), (0, 1, 2), (1, 0, 3), (2, 0, 3), (1, 0, 4)],
        );
        let mut dead = Vec::new();
        a.prune(&|l| l != 1, &mut dead);
        assert_eq!(dead, vec![1]);
        assert_eq!(a.states, 3);
        assert_eq!(a.trans, vec![(0, 0, 1), (1, 0, 2)]);
        assert_eq!(a.finals, vec![false, false, true]);
        assert_eq!(a.start, 0);
    }

    #[test]
    fn pruning_every_way_to_a_final_state_leaves_the_start_alone() {
        let mut a = auto(2, &[1], &[(0, 0, 1), (1, 0, 1)]);
        let mut dead = Vec::new();
        a.prune(&|_| false, &mut dead);
        assert_eq!((a.states, a.start), (1, 0));
        assert!(a.trans.is_empty());
        assert_eq!(a.finals, vec![false]);
        assert_eq!(
            (a.entered.clone(), a.left.clone()),
            (vec![false], vec![false])
        );
    }

    #[test]
    fn a_long_path_is_left_as_it_is_within_the_bound() {
        // a chain of 40,000 operands: the refinement would take a round for each state,
        // which the bound of the reduction does not allow, and pruning is linear
        let n = 40_000u32;
        let trans: Vec<(u32, Role, u32)> = (0..n).map(|s| (s, s % 2, s + 1)).collect();
        let mut a = auto(n + 1, &[n], &trans);
        let same = a.clone();
        let start = std::time::Instant::now();
        a.reduce(true, &|r, s| r == s, 1);
        assert_eq!(a, same);
        let mut dead = Vec::new();
        a.prune(&|_| true, &mut dead);
        assert_eq!(a, same);
        a.prune(&|l| l == 0, &mut dead);
        assert_eq!((a.states, a.trans.len()), (1, 0));
        assert!(start.elapsed() < std::time::Duration::from_secs(20));
        // a path within the bound has no two states alike either
        let mut b = auto(4, &[3], &[(0, 0, 1), (1, 0, 2), (2, 0, 3)]);
        let same = b.clone();
        b.reduce(true, &|r, s| r == s, 1);
        assert_eq!(b, same);
    }

    #[test]
    fn many_labels_into_one_target_are_left_within_the_bound() {
        // 4,000 roles from one state into one target: sixteen million pairs with two
        // lookups each pass the bound, so the pass is left out even where it would drop
        // every transition but one
        let n = 4_000u32;
        let trans: Vec<(u32, Role, u32)> = (0..n).map(|l| (0, l, 1)).collect();
        let mut a = auto(2, &[1], &trans);
        let same = a.clone();
        let calls = std::cell::Cell::new(0usize);
        let sub = |_: Role, s: Role| {
            calls.set(calls.get() + 1);
            s == 0
        };
        a.reduce(true, &sub, 1);
        assert_eq!(a, same);
        assert_eq!(calls.get(), 0);
        // within the bound the pass drops them, by the lookups it charged
        let trans: Vec<(u32, Role, u32)> = (0..1_000).map(|l| (0, l, 1)).collect();
        let mut a = auto(2, &[1], &trans);
        a.reduce(true, &sub, 1);
        assert_eq!(a.trans, vec![(0, 0, 1)]);
        assert!(calls.get() <= 2 * 1_000 * 1_000);
        // a hierarchy whose lookups take more steps leaves the same automaton alone
        let mut a = auto(2, &[1], &trans);
        let same = a.clone();
        a.reduce(true, &sub, 10);
        assert_eq!(a, same);
    }

    #[test]
    fn a_state_of_high_degree_charges_its_sorts() {
        // a state with 30,000 transitions into the states of a path of 300, out of their
        // order: the refinement takes a round for each state of the path, and each round
        // charges the sort of the large signature, about 480,000 steps, so the bound
        // ends it after some thirty rounds. A step for each transition would let all
        // 300 rounds run.
        let (fan, path) = (30_000u32, 300u32);
        let mut trans: Vec<(u32, Role, u32)> = (0..fan).map(|k| (0, k, 1 + k % path)).collect();
        trans.extend((1..path).map(|s| (s, 0, s + 1)));
        trans.sort_unstable();
        let mut a = auto(path + 1, &[path], &trans);
        let same = a.clone();
        assert!(300 * (a.states as usize + a.trans.len()) < REDUCE_WORK);
        assert_eq!(a.reduce_within(false, &|r, s| r == s, 1, REDUCE_WORK), 0);
        assert_eq!(a, same);
        // a small automaton leaves nearly all of the bound
        let mut b = auto(3, &[1, 2], &[(0, 0, 1), (0, 0, 2), (1, 0, 2), (2, 0, 2)]);
        assert!(b.reduce_within(true, &|r, s| r == s, 1, REDUCE_WORK) > REDUCE_WORK - 400);
        assert_eq!(b.states, 2);
        assert_eq!((log_steps(0), log_steps(1), log_steps(4)), (1, 2, 4));
    }

    /// Random automata over four roles keep their words under the merge, and under the
    /// drop of covered transitions keep them up to the roles above.
    #[test]
    fn random_automata_keep_their_words() {
        // role 1 is under 0, and 3 under 2 under 0
        let sub = |r: Role, s: Role| r == s || matches!((r, s), (1, 0) | (2, 0) | (3, 0) | (3, 2));
        let mut seed = 0x2545_f491_4f6c_dd1du64;
        let mut rnd = |n: u64| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed % n) as u32
        };
        let (mut merged, mut dropped) = (0, 0);
        for _ in 0..3000 {
            let n = 2 + rnd(5);
            let finals: Vec<u32> = (0..n).filter(|_| rnd(3) == 0).collect();
            let mut trans = Vec::new();
            for _ in 0..rnd(4 * n as u64) {
                trans.push((rnd(n as u64), rnd(4), rnd(n as u64)));
            }
            trans.sort_unstable();
            trans.dedup();
            let a = auto(n, &finals, &trans);
            let before = words(&a, 4, 5);
            let mut m = a.clone();
            m.reduce(false, &sub, 1);
            assert_eq!(words(&m, 4, 5), before, "{a:?}");
            merged += usize::from(m.states < a.states);
            let mut d = a.clone();
            d.reduce(true, &sub, 1);
            let after = words(&d, 4, 5);
            assert!(after.is_subset(&before), "{a:?}");
            assert!(before.iter().all(|w| under(&after, w, &sub)), "{a:?}");
            dropped += usize::from(d.trans.len() < m.trans.len());
            // the marks are those of the transitions
            let mut marked = d.clone();
            marked.mark();
            assert_eq!(marked, d);
        }
        assert!(merged > 300 && dropped > 300, "{merged} {dropped}");
    }

    #[test]
    fn repeated_property_pairs_do_not_expand_quadratically_in_horn() {
        let p = ObjectPropertyExpression::Property(ObjectProperty::new("http://ex.org/p"));
        let q = ObjectPropertyExpression::Property(ObjectProperty::new("http://ex.org/q"));
        let d = DataProperty::new("http://ex.org/d");
        let e = DataProperty::new("http://ex.org/e");

        let obj_same = AxiomKind::DisjointObjectProperties(vec![p.clone(); 500].into());
        let mut it = Interner::new();
        let mut ax = Axioms::default();
        let taken = normalize(&[&obj_same], &mut it, &mut ax, None, &|| false).unwrap();
        assert_eq!(taken, vec![true]);
        assert_eq!(ax.horn.as_ref().unwrap().clash.len(), 1);

        let mut obj_mix_vec = vec![p; 500];
        obj_mix_vec.push(q);
        let obj_mix = AxiomKind::DisjointObjectProperties(obj_mix_vec.into());
        let mut it = Interner::new();
        let mut ax = Axioms::default();
        let taken = normalize(&[&obj_mix], &mut it, &mut ax, None, &|| false).unwrap();
        assert_eq!(taken, vec![true]);
        // (p, p), (p, q), (q, p)
        assert_eq!(ax.horn.as_ref().unwrap().clash.len(), 3);

        let data_same = AxiomKind::DisjointDataProperties(vec![d.clone(); 500].into());
        let mut it = Interner::new();
        let defs = super::super::dtcheck::range::Defs::new(FxHashMap::default());
        let comps =
            super::super::dtcheck::comp::Comps::of(&[&data_same], &defs, &|| false).unwrap();
        it.dt_run = Some(Box::new(super::super::dtcheck::atoms::DtRun {
            comps,
            defs,
            stop: super::super::dtcheck::atoms::Stop::default(),
            budget: None,
            stopped: None,
        }));
        let mut ax = Axioms::default();
        let taken = normalize(&[&data_same], &mut it, &mut ax, None, &|| false).unwrap();
        assert_eq!(taken, vec![true]);
        assert_eq!(ax.dt_disjoint.len(), 1);

        let mut data_mix_vec = vec![d; 500];
        data_mix_vec.push(e);
        let data_mix = AxiomKind::DisjointDataProperties(data_mix_vec.into());
        let mut it = Interner::new();
        let defs = super::super::dtcheck::range::Defs::new(FxHashMap::default());
        let comps = super::super::dtcheck::comp::Comps::of(&[&data_mix], &defs, &|| false).unwrap();
        it.dt_run = Some(Box::new(super::super::dtcheck::atoms::DtRun {
            comps,
            defs,
            stop: super::super::dtcheck::atoms::Stop::default(),
            budget: None,
            stopped: None,
        }));
        let mut ax = Axioms::default();
        let taken = normalize(&[&data_mix], &mut it, &mut ax, None, &|| false).unwrap();
        assert_eq!(taken, vec![true]);
        // (d, d) and (d, e)
        assert_eq!(ax.dt_disjoint.len(), 2);
    }

    #[test]
    fn role_pair_normalization_enforces_post_interning_budget_and_cancellation() {
        use std::cell::Cell;

        // 1. Stale pre-interning baseline gap: 400 fresh distinct object properties
        // produce 400 * 399 = 159,600 symmetric pairs (1,276,800 bytes), while interning
        // those 400 properties + inverses adds > 38 KiB to the interner. A limit just
        // above pre-interning baseline + pair bytes must reject rather than admit an
        // allocation that exceeds the post-normalization budget.
        let distinct_400: Vec<ObjectPropertyExpression> = (0..400)
            .map(|i| {
                ObjectPropertyExpression::Property(ObjectProperty::new(format!(
                    "http://ex.org/prop_{i:04}"
                )))
            })
            .collect();
        let disjoint_400 = AxiomKind::DisjointObjectProperties(distinct_400.into());
        let mut it = Interner::new();
        let mut ax = Axioms::default();
        // Pre-register the scope axiom so `pre_baseline` matches the exact pre-interning
        // baseline that would be observed right before resolving the role operands.
        it.scope_axiom(&disjoint_400);
        let pre_baseline = it.bytes() + ax.bytes();
        let pair_bytes = 400usize * 399 * std::mem::size_of::<(Role, Role)>();
        let tight_limit = pre_baseline + pair_bytes + 1024;
        let err = normalize(
            &[&disjoint_400],
            &mut it,
            &mut ax,
            Some(tight_limit),
            &|| false,
        );
        assert!(
            matches!(err, Err(Halt::Memory(_))),
            "expected Halt::Memory when post-interning + scratch + pairs exceed limit, got {err:?}"
        );

        // Verify a limit above post-interning + scratch + pairs succeeds.
        let mut it_ok = Interner::new();
        let mut ax_ok = Axioms::default();
        let taken = normalize(
            &[&disjoint_400],
            &mut it_ok,
            &mut ax_ok,
            Some(pre_baseline + pair_bytes + 512 * 1024),
            &|| false,
        )
        .unwrap();
        assert_eq!(taken, vec![true]);
        assert_eq!(ax_ok.horn.as_ref().unwrap().clash.len(), 400 * 399);

        // 2. Cancellation before reserve: pre-cancelled stop on a small list of distinct
        // roles must halt before reserving pairs.
        let distinct_20: Vec<ObjectPropertyExpression> = (0..20)
            .map(|i| {
                ObjectPropertyExpression::Property(ObjectProperty::new(format!(
                    "http://ex.org/cancel_{i}"
                )))
            })
            .collect();
        let disjoint_20 = AxiomKind::DisjointObjectProperties(distinct_20.into());
        let mut it = Interner::new();
        let mut ax = Axioms::default();
        let err = normalize(&[&disjoint_20], &mut it, &mut ax, None, &|| true);
        assert!(
            matches!(err, Err(Halt::Stopped)),
            "expected Halt::Stopped before reserve, got {err:?}"
        );

        // 3. Cancellation during operand scan of > POLL_WORK copies of a single object
        // property (zero cross-pairs).
        let p = ObjectPropertyExpression::Property(ObjectProperty::new("http://ex.org/dup_p"));
        let many_same = AxiomKind::DisjointObjectProperties(vec![p; POLL_WORK + 10].into());
        let polls = Cell::new(0usize);
        let mut it = Interner::new();
        let mut ax = Axioms::default();
        let err = normalize(&[&many_same], &mut it, &mut ax, None, &|| {
            polls.set(polls.get() + 1);
            true
        });
        assert!(
            matches!(err, Err(Halt::Stopped)),
            "expected Halt::Stopped during duplicate object-property scan, got {err:?}"
        );
        assert!(polls.get() >= 1, "expected stop() to be polled during scan");

        // 4. Same scan cancellation for DisjointDataProperties.
        let d = DataProperty::new("http://ex.org/dup_d");
        let many_data = AxiomKind::DisjointDataProperties(vec![d; POLL_WORK + 10].into());
        let polls = Cell::new(0usize);
        let mut it = Interner::new();
        let defs = super::super::dtcheck::range::Defs::new(FxHashMap::default());
        let comps =
            super::super::dtcheck::comp::Comps::of(&[&many_data], &defs, &|| false).unwrap();
        it.dt_run = Some(Box::new(super::super::dtcheck::atoms::DtRun {
            comps,
            defs,
            stop: super::super::dtcheck::atoms::Stop::default(),
            budget: None,
            stopped: None,
        }));
        let mut ax = Axioms::default();
        let err = normalize(&[&many_data], &mut it, &mut ax, None, &|| {
            polls.set(polls.get() + 1);
            true
        });
        assert!(
            matches!(err, Err(Halt::Stopped)),
            "expected Halt::Stopped during duplicate data-property scan, got {err:?}"
        );
        assert!(polls.get() >= 1, "expected stop() to be polled during scan");
    }

    #[test]
    fn pair_budget_stays_lazy_when_unbounded_or_unused_and_caches_once() {
        let mut it = Interner::new();
        let mut ax = Axioms::default();
        for i in 0..200 {
            let a = it.class(&Class::new(format!("http://ex.org/A{i}")));
            let b = it.class(&Class::new(format!("http://ex.org/B{i}")));
            ax.disjoint.push(vec![a, b]);
        }

        // Unbounded budget never scans ax.bytes() or dt_run_static_bytes().
        let mut unbounded = PairBudget::new(None, &ax);
        unbounded.check(&it, 1_000_000).unwrap();
        assert!(unbounded.ax_bytes.is_none());
        assert!(unbounded.dt_static_bytes.is_none());

        // Bounded budget stays lazy until check() is actually invoked, then caches once.
        let mut bounded = PairBudget::new(Some(64 * 1024 * 1024), &ax);
        assert!(bounded.ax_bytes.is_none());
        assert!(bounded.dt_static_bytes.is_none());
        bounded.check(&it, 0).unwrap();
        let cached_ax = bounded.ax_bytes.expect("cached ax.bytes()");
        assert_eq!(cached_ax, ax.bytes());
        assert_eq!(bounded.dt_static_bytes, Some(0));
    }

    #[test]
    fn role_pair_aggregate_commit_respects_memory_budget_in_horn() {
        // 1. Multiple DisjointObjectProperties axioms committing into `h.clash`.
        let distinct_400: Vec<ObjectPropertyExpression> = (0..400)
            .map(|i| {
                ObjectPropertyExpression::Property(ObjectProperty::new(format!(
                    "http://ex.org/horn_agg_{i:04}"
                )))
            })
            .collect();
        let disjoint_400 = AxiomKind::DisjointObjectProperties(distinct_400.clone().into());
        let dup_first = AxiomKind::DisjointObjectProperties(
            vec![distinct_400[0].clone(), distinct_400[0].clone()].into(),
        );
        let pair_bytes = 400usize * 399 * std::mem::size_of::<(Role, Role)>();

        let mut it = Interner::new();
        let mut ax = Axioms::default();
        let pre_baseline = it.bytes() + ax.bytes();
        // Fits the per-axiom buffers (~1.22 MiB + overhead) but not simultaneous source +
        // destination buffers (~2.44 MiB) during commit.
        let tight_commit_limit = pre_baseline + pair_bytes + 512 * 1024;
        let err = normalize(
            &[&disjoint_400, &dup_first],
            &mut it,
            &mut ax,
            Some(tight_commit_limit),
            &|| false,
        );
        assert!(
            matches!(err, Err(Halt::Memory(_))),
            "expected Halt::Memory when Horn clash commit exceeds budget, got {err:?}"
        );
        assert!(
            ax.horn.is_none(),
            "ax must remain unmodified on Halt::Memory"
        );

        let mut it_ok = Interner::new();
        let mut ax_ok = Axioms::default();
        let taken = normalize(
            &[&disjoint_400, &dup_first],
            &mut it_ok,
            &mut ax_ok,
            Some(pre_baseline + 2 * pair_bytes + 512 * 1024),
            &|| false,
        )
        .unwrap();
        assert_eq!(taken, vec![true, true]);
        assert_eq!(ax_ok.horn.as_ref().unwrap().clash.len(), 400 * 399 + 1);

        // 2. Multiple DisjointDataProperties axioms committing into `ax.dt_disjoint`.
        let dt_400_props: Vec<DataProperty> = (0..400)
            .map(|i| DataProperty::new(format!("http://ex.org/horn_dt_agg_{i:04}")))
            .collect();
        let dt_400 = AxiomKind::DisjointDataProperties(dt_400_props.clone().into());
        let dt_dup = AxiomKind::DisjointDataProperties(
            vec![dt_400_props[0].clone(), dt_400_props[0].clone()].into(),
        );
        let dt_pair_bytes = (400usize * 399 / 2) * std::mem::size_of::<(Role, Role)>();

        let make_dt_interner = || {
            let mut it = Interner::new();
            let defs = super::super::dtcheck::range::Defs::new(FxHashMap::default());
            let comps =
                super::super::dtcheck::comp::Comps::of(&[&dt_400, &dt_dup], &defs, &|| false)
                    .unwrap();
            it.dt_run = Some(Box::new(super::super::dtcheck::atoms::DtRun {
                comps,
                defs,
                stop: super::super::dtcheck::atoms::Stop::default(),
                budget: None,
                stopped: None,
            }));
            it
        };

        let mut it_dt = make_dt_interner();
        let mut ax_dt = Axioms::default();
        let dt_baseline = it_dt.bytes() + ax_dt.bytes();
        let err_dt = normalize(
            &[&dt_400, &dt_dup],
            &mut it_dt,
            &mut ax_dt,
            Some(dt_baseline + dt_pair_bytes + 256 * 1024),
            &|| false,
        );
        assert!(
            matches!(err_dt, Err(Halt::Memory(_))),
            "expected Halt::Memory when Horn dt_disjoint commit exceeds budget, got {err_dt:?}"
        );
        assert!(
            ax_dt.dt_disjoint.is_empty(),
            "ax.dt_disjoint must remain empty on Halt::Memory"
        );

        let mut it_dt_ok = make_dt_interner();
        let mut ax_dt_ok = Axioms::default();
        let taken_dt = normalize(
            &[&dt_400, &dt_dup],
            &mut it_dt_ok,
            &mut ax_dt_ok,
            Some(dt_baseline + 2 * dt_pair_bytes + 512 * 1024),
            &|| false,
        )
        .unwrap();
        assert_eq!(taken_dt, vec![true, true]);
        assert_eq!(ax_dt_ok.dt_disjoint.len(), 400 * 399 / 2 + 1);
    }

    /// A pair check brings the build's baseline up to the interner once, so interner
    /// growth that a conversion transferred into the baseline is not charged again, and
    /// the bytes the normalization holds stay charged until the build ends its pairs, so
    /// an admission between two checks sees them, under the caller's limit and under the
    /// pool's grant alone (roadmap item 1388).
    #[test]
    fn pair_checks_count_the_interner_once_and_hold_live_pairs() {
        use crate::classify::Limits;
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};
        let cap = 64usize << 20;
        for pool in [false, true] {
            let ax = Axioms::default();
            let mut it = Interner::new();
            let granted = Arc::new(AtomicUsize::new(0));
            let g = granted.clone();
            let limits = if pool {
                Limits {
                    charge: Some(Arc::new(move |n| {
                        // a refused grant is not taken
                        let was = g.load(Ordering::Relaxed);
                        if was + n > cap {
                            return false;
                        }
                        g.store(was + n, Ordering::Relaxed);
                        true
                    })),
                    ..Limits::default()
                }
            } else {
                Limits {
                    max_memory: Some(cap),
                    ..Limits::default()
                }
            };
            let b = super::super::numeric::Budget::new(&limits, 0, None);
            it.ranges.begin(b.clone());
            b.refresh_base(it.bytes()).unwrap();
            b.begin_pairs(0);
            let mut pb = PairBudget::new(None, &ax).pooled(&it);
            assert!(pb.is_bounded());
            // growth during the normalization that a conversion admitted and transferred
            // into the baseline
            let before = it.bytes();
            for i in 0..20_000 {
                it.class(&Class::new(format!("http://ex.org/pair_once_{i}")));
            }
            let grown = it.bytes() - before;
            assert!(grown > 1 << 20, "{grown}");
            b.grow_base(grown).unwrap();
            // what is live once leaves this much room
            let room = cap - it.bytes();
            assert!(
                pb.check(&it, room - 4096).is_ok(),
                "pool {pool}: the growth is charged twice"
            );
            assert!(pb.check(&it, room + 4096).is_err(), "pool {pool}");
            // the held bytes take their room from a later admission
            pb.set_accum(room / 2);
            assert!(
                b.charge_scratch(room / 2 + 4096).is_err(),
                "pool {pool}: an admission beside the pairs passes the cap"
            );
            b.charge_scratch(room / 2 - 4096).unwrap();
            b.release_scratch(room / 2 - 4096);
            assert!(pb.check(&it, room / 2 + 4096).is_err(), "pool {pool}");
            // once the build ends the pairs, their bytes give way
            b.end_pairs();
            b.charge_scratch(room - 4096).unwrap();
            b.release_scratch(room - 4096);
            it.ranges.end();
        }
    }
}
