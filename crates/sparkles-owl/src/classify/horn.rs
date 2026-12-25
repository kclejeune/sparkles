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
    Axioms, BOTTOM, Ex, Halt, Interner, NO_ROLE, Node, POLL_WORK, Role, RoleDisjointGroup,
    RoleName, Roles, Scope, TOP, class_expression, normalize_role_disjoint_group,
    role_disjoint_pair,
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
    /// declared groups of object roles that cannot link one pair of elements together
    pub clash: Vec<RoleDisjointGroup>,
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
    /// whether this run intends to run [`defer_states`] after `Index::build`, in which case
    /// automaton states keep their original transitions-only `told` shape
    pub defer_requested: bool,
}

impl HornAx {
    pub fn bytes_poll<E>(&self, tick: &mut impl FnMut(usize) -> Result<(), E>) -> Result<usize, E> {
        let mut total = self
            .clash
            .capacity()
            .saturating_mul(std::mem::size_of::<RoleDisjointGroup>())
            + self.premises.capacity() * 4
            + self.autos.capacity() * std::mem::size_of::<(Role, Nfa)>();
        for g in &self.clash {
            tick(1)?;
            total = total.saturating_add(
                g.capacity()
                    .saturating_mul(std::mem::size_of::<(Role, bool)>()),
            );
        }
        for a in self.autos.values() {
            tick(1)?;
            total += a.trans.capacity() * std::mem::size_of::<(u32, Option<Role>, u32)>();
        }
        Ok(total)
    }

    pub fn logical_bytes(&self) -> usize {
        self.clash
            .iter()
            .map(|g| {
                std::mem::size_of::<RoleDisjointGroup>()
                    + g.len() * std::mem::size_of::<(Role, bool)>()
            })
            .sum::<usize>()
            + self.premises.len() * 4
            + self.autos.len() * std::mem::size_of::<(Role, Nfa)>()
            + self
                .autos
                .values()
                .map(|a| a.trans.len() * std::mem::size_of::<(u32, Option<Role>, u32)>())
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
    /// Enough recursive existential inclusions to justify a proof table.
    pub recursive_existentials: bool,
    /// The normalized index admits sharing between recursive existential
    /// witnesses. Nominals may occur only as assertion roots.
    pub share_successors: bool,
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
    /// private atomic markers introduced for negative (body) existential restrictions:
    /// sorted by marker `Ex`, mapping `M -> (r, F_body, orig_exist)` where `∃r.F_body ⊑ M`
    pub body_exist: Vec<(Ex, (Role, Ex, Ex))>,
    /// compact immutable per-holder blocks of pure universals split out of `Index::told`
    /// in non-Tier-D Horn runs (Wave OBO-Horn-2A)
    pub blocks: HolderBlocks,
    /// what a run that defers the states of the automata reads, which only the run that
    /// starts again after the Horn rules passed their memory budget builds
    /// ([`defer_states`])
    pub defer: Option<Box<Defer>>,
}

/// Compact immutable per-holder blocks of pure universals split out of `Index::told`.
///
/// A holder `h` with pure universals gets a 1-based block id `bid = block_id[h]`
/// (`0` when `h` has no pure universals). For block index `i = bid - 1`:
/// - `all[all_at[i]..all_at[i + 1]]` holds every `(role, filler)` pure universal told
///   of `h`, partitioned in place with zero heap allocation by
///   [`HolderBlocks::apply_absorbed`] so the prefix of length `r3_len[i]` holds
///   non-absorbed R3 pairs (sorted by `(role, filler)`) and the suffix holds
///   absorbed-filler pairs.
/// - `r3_roles[r3_roles_at[i]..r3_roles_at[i] + r3_roles_len[i]]` holds the sorted,
///   deduplicated roles of the non-absorbed R3 slice.
/// - `r4[r4_at[i]..r4_at[i + 1]]` holds the sorted, deduplicated `(inv(role), filler)`
///   pairs for every pure universal of `h` whose role has an inverse (including absorbed
///   fillers, since R4 still propagates absorbed fillers to predecessors).
#[derive(Clone, Default)]
pub struct HolderBlocks {
    pub block_id: Vec<u32>,
    pub all_at: Vec<u32>,
    pub all: Vec<(Role, Ex)>,
    pub r3_len: Vec<u32>,
    pub r3_roles_at: Vec<u32>,
    pub r3_roles_len: Vec<u32>,
    pub r3_roles: Vec<Role>,
    pub r4_at: Vec<u32>,
    pub r4: Vec<(Role, Ex)>,
}

/// A run owns the masks for exactly one closed role hierarchy and one
/// partition of the holder blocks. A rebase starts a new run. Rows are
/// indexed by incoming role and never contain filler identities.
#[derive(Default)]
pub(super) struct RoleMasks {
    offsets: Vec<[u32; 2]>,
    masks: Vec<u32>,
    width: usize,
}

impl RoleMasks {
    const LIMIT: usize = 2 << 20;
    const MAX_LEN: usize = 32;

    pub(super) fn build(
        blocks: &HolderBlocks,
        sup: &[Vec<Role>],
        mut admit: impl FnMut(usize) -> bool,
        poll: impl Fn() -> bool,
    ) -> Option<Self> {
        // Bound the role dimension independently of the size of the
        // hierarchy. Unmapped roles and shapes use the ordinary matcher.
        let width = sup.len().min(256);
        let count = blocks.r3_len.len();
        let bytes = count.checked_mul(size_of::<[u32; 2]>())?;
        if width == 0 || count == 0 || bytes >= Self::LIMIT || !admit(bytes) {
            return None;
        }
        let mut offsets = vec![[u32::MAX; 2]; count];
        let mut words = 0;
        let max_words = (Self::LIMIT - bytes) / size_of::<u32>();
        // The temporary table stores representative block IDs. Look up
        // the entire ordered role sequence on every hash collision.
        let block = |bid, dir| {
            if dir == 0 {
                blocks.r3_by_id(bid)
            } else {
                blocks.r4_by_id(bid)
            }
        };
        for dir in [0, 1] {
            let mut reps = [0u32; 1024];
            for i in 0..count {
                if i.is_multiple_of(64) && !poll() {
                    return None;
                }
                let bid = i as u32 + 1;
                let pairs = block(bid, dir);
                if !(2..=Self::MAX_LEN).contains(&pairs.len())
                    || pairs[0].0 == pairs[pairs.len() - 1].0
                {
                    continue;
                }
                let hash = pairs
                    .iter()
                    .fold(0u32, |h, &(r, _)| h.wrapping_mul(16777619) ^ r);
                for probe in 0..16 {
                    let slot = &mut reps[(hash as usize).wrapping_add(probe) & 1023];
                    if *slot == 0 {
                        if words + width <= max_words {
                            *slot = bid;
                            offsets[i][dir] = words as u32;
                            words += width;
                        }
                        break;
                    }
                    let other = block(*slot, dir);
                    if pairs.len() == other.len()
                        && pairs.iter().zip(other).all(|(a, b)| a.0 == b.0)
                    {
                        offsets[i][dir] = offsets[*slot as usize - 1][dir];
                        break;
                    }
                }
            }
        }
        if words == 0 || !admit(words * size_of::<u32>()) {
            return None;
        }
        let mut masks = Vec::with_capacity(words);
        for dir in [0, 1] {
            for (i, row) in offsets.iter().enumerate() {
                if i.is_multiple_of(256) && !poll() {
                    return None;
                }
                // Only the first holder for a shape has the next offset.
                if row[dir] as usize != masks.len() {
                    continue;
                }
                let pairs = block(i as u32 + 1, dir);
                for (r, supers) in sup[..width].iter().enumerate() {
                    if r.is_multiple_of(32) && !poll() {
                        return None;
                    }
                    let mut mask = 0;
                    for (pos, &(s, _)) in pairs.iter().enumerate() {
                        if super::saturate::role_sub_sup(r as Role, supers, s) {
                            mask |= 1 << pos;
                        }
                    }
                    masks.push(mask);
                }
            }
        }
        debug_assert_eq!(masks.len(), words);
        Some(Self {
            offsets,
            masks,
            width,
        })
    }

    #[inline]
    pub(super) fn get<const INVERSE: bool>(&self, bid: u32, role: Role) -> Option<u32> {
        if role as usize >= self.width {
            return None;
        }
        let offset = self.offsets.get(bid.wrapping_sub(1) as usize)?[INVERSE as usize];
        if offset == u32::MAX {
            return None;
        }
        Some(self.masks[offset as usize + role as usize])
    }
}

/// A mask spans at most one polling boundary. Count even unmatched
/// positions, and poll before the filler at that boundary, if any.
#[inline]
pub(super) fn visit_mask<const INTERVAL: usize>(
    pairs: &[(Role, Ex)],
    mask: u32,
    work: &mut usize,
    mut visit: impl FnMut(Option<Ex>) -> bool,
) -> bool {
    debug_assert!(pairs.len() <= INTERVAL && pairs.len() <= 32);
    let poll_at = INTERVAL - 1 - *work % INTERVAL;
    *work = work.wrapping_add(pairs.len());
    let mut todo = mask;
    if poll_at < pairs.len() {
        todo |= 1 << poll_at;
    }
    while todo != 0 {
        let pos = todo.trailing_zeros() as usize;
        todo &= todo - 1;
        if pos == poll_at {
            if !visit(None) {
                return false;
            }
            if mask & (1 << pos) == 0 {
                continue;
            }
        }
        if !visit(Some(pairs[pos].1)) {
            return false;
        }
    }
    true
}

impl HolderBlocks {
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.r3_len.is_empty()
    }

    #[inline]
    pub fn id_of(&self, holder: Ex) -> u32 {
        self.block_id.get(holder as usize).copied().unwrap_or(0)
    }

    #[inline]
    pub fn has(&self, holder: Ex) -> bool {
        self.id_of(holder) != 0
    }

    #[inline]
    pub fn all_by_id(&self, bid: u32) -> &[(Role, Ex)] {
        if bid == 0 {
            return &[];
        }
        let i = (bid - 1) as usize;
        &self.all[self.all_at[i] as usize..self.all_at[i + 1] as usize]
    }

    #[inline]
    pub fn all_of(&self, holder: Ex) -> &[(Role, Ex)] {
        self.all_by_id(self.id_of(holder))
    }

    #[inline]
    pub fn r3_by_id(&self, bid: u32) -> &[(Role, Ex)] {
        if bid == 0 {
            return &[];
        }
        let i = (bid - 1) as usize;
        let start = self.all_at[i] as usize;
        &self.all[start..start + self.r3_len[i] as usize]
    }

    #[inline]
    pub fn r3_of(&self, holder: Ex) -> &[(Role, Ex)] {
        self.r3_by_id(self.id_of(holder))
    }

    #[inline]
    pub fn r3_roles_by_id(&self, bid: u32) -> &[Role] {
        if bid == 0 {
            return &[];
        }
        let i = (bid - 1) as usize;
        let start = self.r3_roles_at[i] as usize;
        &self.r3_roles[start..start + self.r3_roles_len[i] as usize]
    }

    #[inline]
    pub fn r4_by_id(&self, bid: u32) -> &[(Role, Ex)] {
        if bid == 0 {
            return &[];
        }
        let i = (bid - 1) as usize;
        &self.r4[self.r4_at[i] as usize..self.r4_at[i + 1] as usize]
    }

    #[inline]
    pub fn r4_of(&self, holder: Ex) -> &[(Role, Ex)] {
        self.r4_by_id(self.id_of(holder))
    }

    /// Partitions each block's `all` slice in place with zero heap allocation so
    /// non-absorbed fillers form the sorted R3 prefix `[start..start + r3_len[i]]` and
    /// absorbed fillers follow in the suffix, updating `r3_len` and `r3_roles` in place.
    pub fn apply_absorbed(&mut self, flags: &[u8]) {
        if self.r3_len.is_empty() {
            return;
        }
        let is_abs = |a: Ex| {
            flags
                .get(a as usize)
                .is_some_and(|&f| f & HornIx::ABSORBED != 0)
        };
        for i in 0..self.r3_len.len() {
            let start = self.all_at[i] as usize;
            let end = self.all_at[i + 1] as usize;
            let slice = &mut self.all[start..end];
            let was_partitioned = (self.r3_len[i] as usize) < slice.len();
            if !was_partitioned && !slice.iter().any(|&(_, a)| is_abs(a)) {
                continue;
            }
            // In-place Lomuto partition preserves the sorted order of non-absorbed pairs
            // when `slice` starts sorted; a repeat call re-sorts the prefix in place.
            let mut write = 0usize;
            for read in 0..slice.len() {
                if !is_abs(slice[read].1) {
                    slice.swap(write, read);
                    write += 1;
                }
            }
            if was_partitioned {
                slice[..write].sort_unstable();
            }
            debug_assert!(
                slice[..write].windows(2).all(|w| w[0] <= w[1]),
                "HolderBlocks R3 prefix must remain sorted by (role, filler)"
            );
            self.r3_len[i] = write as u32;
            let rs = self.r3_roles_at[i] as usize;
            let mut rw = rs;
            let mut last: Option<Role> = None;
            for &(s, _) in &slice[..write] {
                if last != Some(s) {
                    self.r3_roles[rw] = s;
                    rw += 1;
                    last = Some(s);
                }
            }
            self.r3_roles_len[i] = (rw - rs) as u32;
        }
    }

    pub fn bytes(&self) -> usize {
        self.block_id.capacity() * size_of::<u32>()
            + self.all_at.capacity() * size_of::<u32>()
            + self.all.capacity() * size_of::<(Role, Ex)>()
            + self.r3_len.capacity() * size_of::<u32>()
            + self.r3_roles_at.capacity() * size_of::<u32>()
            + self.r3_roles_len.capacity() * size_of::<u32>()
            + self.r3_roles.capacity() * size_of::<Role>()
            + self.r4_at.capacity() * size_of::<u32>()
            + self.r4.capacity() * size_of::<(Role, Ex)>()
    }

    pub fn logical_bytes(&self) -> usize {
        self.block_id.len() * size_of::<u32>()
            + self.all_at.len() * size_of::<u32>()
            + self.all.len() * size_of::<(Role, Ex)>()
            + self.r3_len.len() * size_of::<u32>()
            + self.r3_roles_at.len() * size_of::<u32>()
            + self.r3_roles_len.len() * size_of::<u32>()
            + self.r3_roles.len() * size_of::<Role>()
            + self.r4_at.len() * size_of::<u32>()
            + self.r4.len() * size_of::<(Role, Ex)>()
    }
}

#[cfg(test)]
thread_local! {
    static HOLDER_BLOCKS_OVERRIDE: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

/// Overrides whether [`super::index::Index::build`] splits pure universals into
/// [`HolderBlocks`] for the duration of `f` (tests only).
#[cfg(test)]
pub fn with_holder_blocks<T>(enabled: bool, f: impl FnOnce() -> T) -> T {
    struct Restore(Option<bool>);
    impl Drop for Restore {
        fn drop(&mut self) {
            HOLDER_BLOCKS_OVERRIDE.with(|c| c.set(self.0));
        }
    }
    let _restore = Restore(HOLDER_BLOCKS_OVERRIDE.with(|c| c.replace(Some(enabled))));
    f()
}

/// Whether [`super::index::Index::build`] splits pure universals into [`HolderBlocks`].
#[cfg(test)]
#[inline]
pub(super) fn holder_blocks_enabled() -> bool {
    HOLDER_BLOCKS_OVERRIDE.with(|c| c.get()).unwrap_or(true)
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
        size_of::<Self>()
            + self.state.capacity() * 4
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
    /// Set on `TOP` when automaton-state or body-marker subsumption edges were emitted,
    /// enabling `SuccessorProofs` antichain pruning in R3/extend even without `share_successors`.
    pub const FRESH_SUB: u8 = 16;
    /// Set on TOP when the absorption check proved that individuals occur
    /// only as assertion roots. No successor can acquire a nominal core.
    pub const ROOTS_ONLY: u8 = 32;

    #[inline]
    pub fn is(&self, e: Ex, flag: u8) -> bool {
        self.flags.get(e as usize).is_some_and(|&f| f & flag != 0)
    }

    #[inline]
    pub fn has_fresh_subsumptions(&self) -> bool {
        self.is(super::index::TOP, Self::FRESH_SUB)
    }

    pub fn bytes(&self) -> usize {
        self.flags.capacity()
            + self.dead.capacity() * size_of::<Role>()
            + self.uncounted.capacity()
            + self.top_atmost.capacity() * size_of::<(Role, Ex)>()
            + self.body_exist.capacity() * size_of::<(Ex, (Role, Ex, Ex))>()
            + self.blocks.bytes()
            + self.defer.as_ref().map_or(0, |d| d.bytes())
    }

    pub fn logical_bytes(&self) -> usize {
        self.flags.len()
            + self.dead.len() * size_of::<Role>()
            + self.uncounted.len()
            + self.top_atmost.len() * size_of::<(Role, Ex)>()
            + self.body_exist.len() * size_of::<(Ex, (Role, Ex, Ex))>()
            + self.blocks.logical_bytes()
            + self.defer.as_ref().map_or(0, |d| d.logical_bytes())
    }

    /// The `(role, body_filler, orig_exist)` provenance of a body-existential marker, if `e`
    /// is one.
    #[inline]
    pub fn body_exist(&self, e: Ex) -> Option<(Role, Ex, Ex)> {
        self.body_exist
            .binary_search_by_key(&e, |&(m, _)| m)
            .ok()
            .map(|i| self.body_exist[i].1)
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

/// Estimate the product of candidate unfoldings and incoming fillers from
/// the normalized expression index. This is only a scheduling hint. Many
/// pairs never meet, and only defer_states can certify dependency groups.
/// Bound the role directory on the stack and decline larger vocabularies.
pub(super) fn high_fanout(
    ax: &HornAx,
    it: &Interner,
    mut poll: impl FnMut() -> Result<(), super::Error>,
) -> Result<bool, super::Error> {
    #[cfg(test)]
    if matches!(defer_mode(), DeferStates::Predict(_)) {
        return Ok(true);
    }
    const ROLES: usize = 4096;
    const PRODUCTS: u64 = 5_000_000;
    if ax.autos.is_empty() || it.roles.len() > ROLES || it.nodes.len() < 4096 {
        return Ok(false);
    }
    let mut fillers = [0u32; ROLES];
    for (i, node) in it.nodes.iter().enumerate() {
        if i.is_multiple_of(POLL_WORK) {
            poll()?;
        }
        if let Node::Exist(r, _) = *node {
            let Some(count) = fillers.get_mut(r as usize) else {
                return Ok(false);
            };
            *count = count.saturating_add(1);
        }
    }
    let mut score = 0u64;
    for (&r, nfa) in &ax.autos {
        poll()?;
        let Some(&width) = fillers.get(r as usize) else {
            return Ok(false);
        };
        // An existential can induce an unfolding on the inverse role.
        // Count a role only once, even for a symmetric role.
        let inverse = it
            .roles
            .get(r as usize)
            .and_then(|name| inverse(it, name))
            .filter(|&inv| inv != r)
            .and_then(|inv| fillers.get(inv as usize))
            .copied()
            .unwrap_or(0);
        score = score.saturating_add(
            u64::from(width)
                .saturating_mul(u64::from(inverse.max(width)))
                .saturating_mul(u64::from(nfa.states)),
        );
    }
    Ok(score > PRODUCTS)
}

#[test]
fn r2_predictor_and_mirrors_borrow_long_iris() {
    let mut it = Interner::new();
    let p = ObjectProperty::new(format!("urn:{}", "z".repeat(1 << 18)));
    let r = it.object_role(&p);
    let inv = it.role(RoleName::Inverse(p));
    let mut ax = HornAx::default();
    for _ in 0..4096 {
        let f = it.fresh_class();
        it.node(Node::Exist(r, f));
    }
    ax.autos.insert(
        r,
        Nfa {
            states: 2,
            ..Default::default()
        },
    );
    let (result, sample) = super::numeric::tests::measure(|| {
        (
            inverse(&it, &it.roles[r as usize]),
            inverse(&it, &it.roles[inv as usize]),
            high_fanout(&ax, &it, || Ok(())).unwrap(),
        )
    });
    assert_eq!(result, (Some(inv), Some(r), true));
    assert_eq!(sample.alloc_events, 0);
}

#[test]
fn fanout_hint_requires_an_automaton_and_polls_the_scan() {
    let mut it = Interner::new();
    let r = it.object_role(&ObjectProperty::new("urn:r"));
    let mut ax = HornAx::default();
    for _ in 0..4096 {
        let f = it.fresh_class();
        it.node(Node::Exist(r, f));
    }
    assert!(!high_fanout(&ax, &it, || Ok(())).unwrap());
    ax.autos.insert(
        r,
        Nfa {
            states: 2,
            ..Default::default()
        },
    );
    assert!(high_fanout(&ax, &it, || Ok(())).unwrap());
    assert!(matches!(
        high_fanout(&ax, &it, || Err(super::Error::Cancelled)),
        Err(super::Error::Cancelled)
    ));
}

/// Initial reservation for the expression and role tables. This is only a
/// starting grant. Multiple restrictions can share an entire told closure,
/// so even the conjunction partners can exceed the size of the index.
pub fn defer_scratch(nodes: usize, roles: &super::index::Roles) -> usize {
    // Exercise a grant larger than earlier normalization credit on a small fixture.
    #[cfg(test)]
    if let DeferStates::Predict(scratch) = defer_mode() {
        return scratch;
    }
    let role_count = roles.sup.len();
    let sup_edges: usize = roles.sup.iter().map(Vec::len).sum();
    let comp_edges: usize = roles.comp.edge_count();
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

/// The flat need and conflict tables use half-open u32 ranges. If an
/// offset cannot be represented, leave the entire unfolding eager.
fn defer_range(start: usize, len: usize) -> Option<(u32, u32)> {
    Some((
        u32::try_from(start).ok()?,
        u32::try_from(start.checked_add(len)?).ok()?,
    ))
}

#[test]
fn r3_deferred_offsets_cannot_wrap() {
    let end = u32::MAX as usize;
    assert_eq!(defer_range(end - 1, 1), Some((u32::MAX - 1, u32::MAX)));
    assert_eq!(defer_range(end, 1), None);
    assert_eq!(defer_range(1, usize::MAX), None);
}

/// Builds the tables of a run that defers the states of the automata
/// ([`HornIx::defer`]), or none when `stop` says the run's deadline or cancellation came
/// or the index has no such state. A refused allocation or unrepresentable
/// offset also returns none. The meter admits scratch and output together,
/// including repeated visits to the same partners from different unfoldings.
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
pub fn defer_states(
    ix: &super::index::Index,
    meter: &crate::transform::Meter<'_>,
    stop: &dyn Fn() -> bool,
) -> Option<Box<Defer>> {
    use crate::transform::Meter;

    fn push<T>(meter: &Meter<'_>, v: &mut Vec<T>, x: T) -> Option<()> {
        meter.push(v, x).then_some(())
    }
    fn extend<T: Copy>(meter: &Meter<'_>, v: &mut Vec<T>, xs: &[T]) -> Option<()> {
        meter.reserve(v, xs.len()).then_some(())?;
        v.extend_from_slice(xs);
        Some(())
    }
    fn buffer<T>(meter: &Meter<'_>, len: usize) -> Option<Vec<T>> {
        let bytes = len.checked_mul(size_of::<T>())?;
        meter.grow(bytes).then(|| Vec::with_capacity(len))
    }
    fn filled<T: Clone>(meter: &Meter<'_>, len: usize, x: T) -> Option<Vec<T>> {
        let mut v = buffer(meter, len)?;
        v.resize(len, x);
        Some(v)
    }
    fn release<T>(meter: &Meter<'_>, v: Vec<T>) {
        let bytes = v.capacity() * size_of::<T>();
        drop(v);
        meter.free(bytes);
    }

    let h = ix.horn.as_ref()?;
    let n = h.flags.len();
    u32::try_from(n).ok()?;
    let mut work = 0usize;
    let mut tick = |w: usize| {
        let before = work;
        work = work.saturating_add(w);
        before / POLL_WORK != work / POLL_WORK && stop()
    };
    let flag = |e: Ex, f: u8| h.flags.get(e as usize).is_some_and(|&x| x & f != 0);
    let exist_of_node = |e: Ex| -> Option<(Role, Ex)> {
        match ix.head(e).node {
            Node::Exist(r, z) => Some((r, z)),
            Node::Fresh(_) => h.body_exist(e).map(|(r, f, _)| (r, f)),
            _ => None,
        }
    };
    let is_body_marker =
        |e: Ex| matches!(ix.head(e).node, Node::Fresh(_)) && h.body_exist(e).is_some();
    let orig_of_marker = |e: Ex| -> Option<Ex> {
        if matches!(ix.head(e).node, Node::Fresh(_)) {
            h.body_exist(e).map(|(_, _, orig)| orig)
        } else {
            None
        }
    };
    let unread = |e: Ex| {
        let hd = ix.head(e);
        ix.exist_of(hd).is_empty() && ix.disjoint_of(hd).is_empty() && !flag(e, HornIx::FILLER)
    };
    const NONE: u32 = u32::MAX;
    // the fresh classes that can be states, each the root of its unfolding at first, and
    // their transitions
    let mut part: Vec<u32> = filled(meter, n, NONE)?;
    let mut members: Vec<Ex> = Vec::new();
    let mut trans: Vec<(Ex, Role, Ex)> = Vec::new();
    // the existential restriction (or body-existential marker) among each state's told subsumers
    let mut final_of: Vec<Ex> = filled(meter, n, NONE)?;
    for q in 0..n as Ex {
        let hd = ix.head(q);
        if !matches!(hd.node, Node::Fresh(_)) || is_body_marker(q) {
            continue;
        }
        let told = ix.told_of(hd);
        let block = h.blocks.all_of(q);
        if tick(1 + told.len() + block.len()) {
            return None;
        }
        if (told.is_empty() && block.is_empty()) || !ix.conj_of(hd).is_empty() || !unread(q) {
            continue;
        }
        let at = trans.len();
        let mut filler = NONE;
        let mut ok = true;
        for &t in told {
            match ix.head(t).node {
                Node::Forall(l, x) if !flag(t, HornIx::UNFOLDED | HornIx::GLOBAL) => {
                    push(meter, &mut trans, (q, l, x))?
                }
                Node::Exist(..) if filler == NONE => filler = t,
                Node::Fresh(_) if is_body_marker(t) && filler == NONE => filler = t,
                _ => ok = false,
            }
        }
        if ok {
            for &(l, x) in block {
                push(meter, &mut trans, (q, l, x))?;
            }
        }
        if !ok {
            trans.truncate(at);
            continue;
        }
        part[q as usize] = q;
        final_of[q as usize] = filler;
        push(meter, &mut members, q)?;
    }
    if members.is_empty() {
        return None;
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
    let mut bad: Vec<bool> = filled(meter, n, false)?;
    for &(q, _, x) in &trans {
        if tick(1) {
            return None;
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
    let mut node_of: Vec<Ex> = filled(meter, n, NONE)?;
    let mut give = |part: &mut [u32], bad: &mut [bool], q: Ex, e: Ex| {
        let root = find(part, q) as usize;
        if exist_of_node(e).is_none() || (node_of[root] != NONE && node_of[root] != e) {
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
                    *meter.hash_map_entry(&mut owner, e)? = to;
                }
            }
            None => {
                *meter.hash_map_entry(&mut owner, e)? = root;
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
        let block = h.blocks.all_of(p);
        if tick(1 + told.len() + block.len()) {
            return None;
        }
        for &t in told {
            if let Node::Forall(l, x) = ix.head(t).node
                && !flag(t, HornIx::UNFOLDED | HornIx::GLOBAL)
                && part[x as usize] == NONE
                && part[p as usize] == NONE
                && exist_of_node(x).is_some_and(|(r, z)| z == p && back_along(l, r))
                && !owner.contains_key(&x)
            {
                *meter.hash_map_entry(&mut owner, x)? = x;
                node_of[x as usize] = x;
            }
        }
        for &(l, x) in block {
            if part[x as usize] == NONE
                && part[p as usize] == NONE
                && exist_of_node(x).is_some_and(|(r, z)| z == p && back_along(l, r))
                && !owner.contains_key(&x)
            {
                *meter.hash_map_entry(&mut owner, x)? = x;
                node_of[x as usize] = x;
            }
        }
    }
    // the node's own conditions and its told closure, the classes that a context holds
    // with the node. A class of the closure has no consequence beside its conjunctions, its
    // disjointness and the closure's other classes, so that a context that lacks it with
    // the node's states loses only what the profiles watch. A told subsumer that is the
    // node again, as `X ≡ ∃t.Z` gives, is no other consequence.
    let mut fills_universal = FxHashSet::default();
    for &(a, b) in &ix.universal {
        meter.hash_set_insert(&mut fills_universal, a)?;
        meter.hash_set_insert(&mut fills_universal, b)?;
    }
    let mut keyed = FxHashSet::default();
    for k in &ix.keys {
        meter.hash_set_insert(&mut keyed, k.class)?;
    }
    let quiet =
        |x: Ex| !flag(x, HornIx::FILLER) && !fills_universal.contains(&x) && !keyed.contains(&x);
    let mut closure: FxHashMap<Ex, Vec<Ex>> = FxHashMap::default();
    for (&e, &root) in &owner {
        if tick(1) {
            return None;
        }
        if !quiet(e) {
            bad[root as usize] = true;
            continue;
        }
        let orig = orig_of_marker(e).filter(|&o| {
            let ohd = ix.head(o);
            quiet(o)
                && ix.conj_of(ohd).is_empty()
                && ix.exist_of(ohd).is_empty()
                && ix.disjoint_of(ohd).is_empty()
                && !h.blocks.has(o)
                && ix.told_of(ohd).iter().all(|&t| t == e || t == TOP)
        });
        let mut seen: Vec<Ex> = Vec::new();
        let mut ok = !h.blocks.has(e);
        let mut stack = Vec::new();
        if ok {
            extend(meter, &mut stack, ix.told_of(ix.head(e)))?;
        }
        while let Some(x) = stack.pop() {
            if x == e || orig == Some(x) || x == TOP || seen.contains(&x) {
                continue;
            }
            push(meter, &mut seen, x)?;
            let hd = ix.head(x);
            if seen.len() > DEFER_CLOSURE
                || !matches!(hd.node, Node::Class(_))
                || !quiet(x)
                || h.blocks.has(x)
            {
                ok = false;
                break;
            }
            let told = ix.told_of(hd);
            if tick(1 + told.len()) {
                return None;
            }
            extend(meter, &mut stack, told)?;
        }
        release(meter, stack);
        if ok {
            *meter.hash_map_entry(&mut closure, e)? = seen;
        } else {
            release(meter, seen);
            bad[root as usize] = true;
        }
    }
    // every other holder of a state, or of a universal on a state or on the node, is the
    // filler of the node's restriction
    let filler_of = |e: Ex| exist_of_node(e).map_or(NONE, |(_, z)| z);
    for p in 0..n as Ex {
        let told = ix.told_of(ix.head(p));
        let block = h.blocks.all_of(p);
        if tick(1 + told.len() + block.len()) {
            return None;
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
                        if !exist_of_node(x).is_some_and(|(r, _)| back_along(l, r)) {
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
        for &(l, x) in block {
            let root = if part[x as usize] != NONE {
                find(&mut part, x)
            } else {
                match owner.get(&x) {
                    Some(&root) if root != mine => {
                        if !exist_of_node(x).is_some_and(|(r, _)| back_along(l, r)) {
                            bad[root as usize] = true;
                        }
                        root
                    }
                    Some(&root) => root,
                    None => continue,
                }
            };
            if root == mine {
                continue;
            }
            let e = node_of[root as usize];
            if e == NONE || filler_of(e) != p {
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
    let mut atom_stack = Vec::new();
    for (&e, clo) in &closure {
        let root = owner[&e] as usize;
        if bad[root] {
            continue;
        }
        if tick(1 + clo.len()) {
            return None;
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
                return None;
            }
            for &(p, _) in conjs {
                atom_stack.clear();
                push(meter, &mut atom_stack, p)?;
                let mut steps = 0usize;
                while let Some(x) = atom_stack.pop() {
                    steps += 1;
                    if steps > 64 || own(x) {
                        ok = false;
                        break 'all;
                    }
                    push(meter, &mut atoms, x)?;
                    if let Node::Conj(a, b) = ix.head(x).node {
                        push(meter, &mut atom_stack, a)?;
                        push(meter, &mut atom_stack, b)?;
                    }
                }
                if tick(steps) {
                    return None;
                }
                push(meter, &mut conj, p)?;
            }
            let dsets = ix.disjoint_of(hd);
            if tick(dsets.len()) {
                return None;
            }
            for &set in dsets {
                push(meter, &mut disj, (set, y))?;
            }
        }
        if ok {
            conj.sort_unstable();
            conj.dedup();
            atoms.sort_unstable();
            atoms.dedup();
            disj.sort_unstable();
            disj.dedup();
            if !disj.windows(2).any(|w| w[0].0 == w[1].0) {
                *meter.hash_map_entry(&mut partners, e)? = (conj, atoms, disj);
                continue;
            }
        }
        bad[root] = true;
        release(meter, conj);
        release(meter, atoms);
        release(meter, disj);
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
                return None;
            }
            for &x in std::iter::once(&e).chain(clo) {
                *meter.hash_map_entry(&mut clo_occ, x)? += 1;
            }
            for &x in atoms {
                *meter.hash_map_entry(&mut atom_occ, x)? += 1;
            }
            for &(set, y) in disj {
                push(meter, meter.hash_map_entry(&mut set_nodes, set)?, (e, y))?;
            }
        }
        let mut heavy_sets: FxHashSet<u32> = FxHashSet::default();
        let mut conflict_pairs: Vec<(Ex, Ex)> = Vec::new();
        for (&set, list) in &set_nodes {
            if tick(1 + list.len()) {
                return None;
            }
            if list.len() <= 1 {
                continue;
            }
            if list.len() > MAX_CONFLICT_GROUP {
                let first_y = list[0].1;
                if list.iter().any(|&(_, y)| y != first_y) {
                    meter.hash_set_insert(&mut heavy_sets, set)?;
                }
                continue;
            }
            for i in 0..list.len() {
                for j in (i + 1)..list.len() {
                    let (ei, yi) = list[i];
                    let (ej, yj) = list[j];
                    if yi != yj && ei != ej {
                        push(meter, &mut conflict_pairs, (ei.min(ej), ei.max(ej)))?;
                    }
                }
            }
        }
        conflict_pairs.sort_unstable();
        conflict_pairs.dedup();
        for (idx, &(a, b)) in conflict_pairs.iter().enumerate() {
            if tick(1) {
                return None;
            }
            push(meter, meter.hash_map_entry(&mut peer_of, a)?, b)?;
            push(meter, meter.hash_map_entry(&mut peer_of, b)?, a)?;
            let tag = u32::try_from(idx).ok()?;
            push(meter, meter.hash_map_entry(&mut node_tags, a)?, tag)?;
            push(meter, meter.hash_map_entry(&mut node_tags, b)?, tag)?;
        }
        for (&e, peers) in &peer_of {
            if peers.len() > MAX_CONFLICT_DEG {
                bad[owner[&e] as usize] = true;
            }
        }
        let mut has_conj_conflict = false;
        for x in atom_occ.keys() {
            if tick(1) {
                return None;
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
                    return None;
                }
                *meter.hash_map_entry(&mut size, find(&mut part, q))? += 1;
            }
            let mut order: Vec<(usize, usize, Ex)> = buffer(meter, partners.len())?;
            for (&e, (_, atoms, disj)) in &partners {
                let clo = &closure[&e];
                if tick(1 + clo.len() + atoms.len() + disj.len()) {
                    return None;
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
                    push(meter, &mut order, (w, deg, e))?;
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
            let mut withheld = filled(meter, n, false)?;
            let mut required = filled(meter, n, false)?;
            let mut set_owner: FxHashMap<u32, Ex> = FxHashMap::default();
            for (_, _, e) in order {
                let root = owner[&e] as usize;
                if bad[root] {
                    continue;
                }
                let clo = &closure[&e];
                let (_, atoms, disj) = &partners[&e];
                if tick(1 + clo.len() + atoms.len() + disj.len()) {
                    return None;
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
                            *meter.hash_map_entry(&mut set_owner, set)? = y;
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
            return None;
        }
        for &(set, _) in disj {
            meter.hash_map_entry(&mut set_members, set)?;
        }
    }
    if !set_members.is_empty() {
        for x in 0..n as Ex {
            let sets = ix.disjoint_of(ix.head(x));
            if tick(1 + sets.len()) {
                return None;
            }
            for set in sets {
                if let Some(m) = set_members.get_mut(set) {
                    push(meter, m, x)?;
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
            push(meter, meter.hash_map_entry(&mut by_root, root)?, (q, l, x))?;
        }
    }
    let mut turn: FxHashMap<(Role, Role), Vec<Role>> = FxHashMap::default();
    let mut keys: Vec<DeferKey> = Vec::new();
    let mut key_zigs: Vec<(Vec<Role>, Vec<Role>)> = Vec::new();
    type KeyShape = (Vec<Role>, Vec<Role>, Vec<Role>);
    let mut key_of: FxHashMap<KeyShape, u32> = FxHashMap::default();
    let mut roots = buffer(meter, owner.len())?;
    roots.extend(owner.values().copied());
    roots.sort_unstable();
    roots.dedup();
    // Pass 1: assign a DeferKey to each surviving unfolding
    let mut root_key: FxHashMap<u32, u32> = FxHashMap::default();
    for &root in &roots {
        if bad[root as usize] {
            continue;
        }
        if tick(1) {
            return None;
        }
        let ts = by_root.get(&root).map_or(&[][..], Vec::as_slice);
        let mut labels = buffer(meter, ts.len())?;
        labels.extend(ts.iter().map(|t| t.1));
        labels.sort_unstable();
        labels.dedup();
        // roles of links along which a state goes to a successor and returns as a
        // different state
        let mut zig: Vec<Role> = Vec::new();
        // transition labels that change a state to a different state (for loops)
        let mut loop_labels: Vec<Role> = Vec::new();
        for &(a, l, b) in ts {
            if b != a {
                push(meter, &mut loop_labels, l)?;
            }
            for &(b2, l2, c) in ts {
                if tick(1) {
                    return None;
                }
                if b2 != b || c == a {
                    continue;
                }
                let new = !turn.contains_key(&(l, l2));
                let found = meter.hash_map_entry(&mut turn, (l, l2))?;
                if new {
                    if tick(count) {
                        return None;
                    }
                    for r in 0..count as Role {
                        if roles.sub(r, l) && roles.inv(r).is_some_and(|i| roles.sub(i, l2)) {
                            push(meter, found, r)?;
                        }
                    }
                }
                extend(meter, &mut zig, found)?;
            }
        }
        zig.sort_unstable();
        zig.dedup();
        loop_labels.sort_unstable();
        loop_labels.dedup();
        let shape = (labels, zig, loop_labels);
        let key = if let Some(&k) = key_of.get(&shape) {
            release(meter, shape.0);
            release(meter, shape.1);
            release(meter, shape.2);
            k
        } else {
            let (labels, zig, loop_labels) = &shape;
            if tick(count.saturating_mul(1 + labels.len() + loop_labels.len())) {
                return None;
            }
            let k = u32::try_from(keys.len()).ok()?;
            if token_key(token(k, 0)) != k {
                return None;
            }
            let mut loop_roles = Vec::new();
            let mut pass = buffer(meter, count)?;
            for r in 0..count as Role {
                if loop_labels
                    .iter()
                    .any(|&l| roles.sub(r, l) || roles.inv(r).is_some_and(|i| roles.sub(i, l)))
                {
                    push(meter, &mut loop_roles, r)?;
                }
                pass.push(labels.iter().any(|&l| roles.sub(r, l)));
            }
            let mut key_labels = buffer(meter, labels.len())?;
            key_labels.extend_from_slice(labels);
            let mut key_zig = buffer(meter, zig.len())?;
            key_zig.extend_from_slice(zig);
            push(
                meter,
                &mut keys,
                DeferKey {
                    pass,
                    labels: key_labels,
                    has_zig: !zig.is_empty() || !loop_roles.is_empty(),
                },
            )?;
            push(meter, &mut key_zigs, (key_zig, loop_roles))?;
            *meter.hash_map_entry(&mut key_of, shape)? = k;
            k
        };
        *meter.hash_map_entry(&mut root_key, root)? = key;
    }
    // Pass 2: build needs, watch pairs, exist_of triggers, and conflict tags
    let mut state = filled(meter, n, 0u32)?;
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
            return None;
        }
        let group = next_group;
        next_group += 1;
        let e = node_of[root as usize];
        let (conj, disj) = partners
            .get(&e)
            .map_or((&[][..], &[][..]), |(c, _, d)| (c.as_slice(), d.as_slice()));
        let peers = peer_of.get(&e).map_or(&[][..], Vec::as_slice);
        let mut mine = buffer(
            meter,
            conj.len()
                .checked_add(disj.len())?
                .checked_add(peers.len())?,
        )?;
        if tick(conj.len() + disj.len() + peers.len()) {
            return None;
        }
        for &p in conj {
            let t = token(key, p);
            push(meter, &mut mine, t)?;
            push(meter, &mut pairs, (p, t))?;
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
                    push(meter, &mut mine, t)?;
                    push(meter, &mut pairs, (other, t))?;
                }
            } else {
                let id = match emitted_disj.get(&(key, set, own_y)) {
                    Some(&id) => id,
                    None => {
                        let id = next_disj_id;
                        next_disj_id = next_disj_id.checked_add(1)?;
                        *meter.hash_map_entry(&mut emitted_disj, (key, set, own_y))? = id;
                        let t = disj_token(key, id);
                        if tick(members.len()) {
                            return None;
                        }
                        for &m in members {
                            if m != own_y {
                                push(meter, &mut pairs, (m, t))?;
                            }
                        }
                        id
                    }
                };
                push(meter, &mut mine, disj_token(key, id))?;
            }
        }
        if let Some(clo) = closure.get(&e) {
            for &y in std::iter::once(&e).chain(clo) {
                let exs = ix.exist_of(ix.head(y));
                if !exs.is_empty() {
                    if tick(exs.len()) {
                        return None;
                    }
                    for &(s, _) in exs {
                        push(meter, &mut mine, exist_token(key, s))?;
                        push(meter, &mut watched_exist, (key, s))?;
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
                push(meter, &mut mine, token(key, f))?;
                push(meter, &mut pub_for_peers, token(kf, e))?;
            }
        }
        if !pub_for_peers.is_empty() {
            pub_for_peers.sort_unstable();
            pub_for_peers.dedup();
            let z = filler_of(e);
            for &t in &pub_for_peers {
                push(meter, &mut pairs, (e, t))?;
                if z != NONE {
                    push(meter, &mut pairs, (z, t))?;
                }
            }
            *meter.hash_map_entry(&mut root_peer_tokens, root)? = pub_for_peers;
        }
        let tags = if let Some(ts) = node_tags.get(&e) {
            let tags = defer_range(conflict_tags.len(), ts.len())?;
            extend(meter, &mut conflict_tags, ts)?;
            tags
        } else {
            (0, 0)
        };
        mine.sort_unstable();
        mine.dedup();
        let need = defer_range(needs.len(), mine.len())?;
        extend(meter, &mut needs, &mine)?;
        release(meter, mine);
        *meter.hash_map_entry(&mut root_info, root)? = (key, group, need, tags);
        push(
            meter,
            &mut states,
            DeferState {
                key,
                group,
                need,
                tags,
            },
        )?;
        state[e as usize] = u32::try_from(states.len()).ok()?;
    }
    for &q in &members {
        if tick(1) {
            return None;
        }
        let root = find(&mut part, q);
        if let Some(&(key, group, need, tags)) = root_info.get(&root) {
            push(
                meter,
                &mut states,
                DeferState {
                    key,
                    group,
                    need,
                    tags,
                },
            )?;
            state[q as usize] = u32::try_from(states.len()).ok()?;
            if let Some(pt) = root_peer_tokens.get(&root) {
                for &t in pt {
                    push(meter, &mut pairs, (q, t))?;
                }
            }
        }
    }
    if states.is_empty() {
        return None;
    }
    pairs.sort_unstable();
    pairs.dedup();
    u32::try_from(pairs.len()).ok()?;
    let mut watch_at = filled(meter, n.checked_add(1)?, 0u32)?;
    for &(p, _) in &pairs {
        watch_at[p as usize + 1] += 1;
    }
    for i in 0..n {
        watch_at[i + 1] += watch_at[i];
    }
    let mut watch = buffer(meter, pairs.len())?;
    watch.extend(pairs.iter().map(|&(_, t)| t));
    release(meter, pairs);
    // the roles of the universals whose filler is a state, and those of the at-most
    // restrictions
    let mut offered: Vec<Role> = Vec::new();
    let mut most: Vec<Role> = Vec::new();
    for e in 0..n as Ex {
        if tick(1) {
            return None;
        }
        match ix.head(e).node {
            Node::Forall(s, q) if state[q as usize] != 0 => push(meter, &mut offered, s)?,
            Node::AtMost1(s, _) => push(meter, &mut most, s)?,
            _ => {}
        }
    }
    offered.sort_unstable();
    offered.dedup();
    most.sort_unstable();
    most.dedup();
    let mut zig_keys: Vec<Vec<u32>> = filled(meter, count, Vec::new())?;
    let mut loop_zig_keys: Vec<Vec<u32>> = filled(meter, count, Vec::new())?;
    for (k, (zig, lzig)) in key_zigs.iter().enumerate() {
        for &r in zig {
            push(meter, &mut zig_keys[r as usize], k as u32)?;
        }
        for &r in lzig {
            push(meter, &mut loop_zig_keys[r as usize], k as u32)?;
        }
    }
    let mut link_exist: Vec<Vec<u64>> = filled(meter, count, Vec::new())?;
    let mut succ_exist: Vec<Vec<u64>> = filled(meter, count, Vec::new())?;
    let mut loop_exist: Vec<Vec<u64>> = filled(meter, count, Vec::new())?;
    let mut back_exist: Vec<Vec<u64>> = filled(meter, count, Vec::new())?;
    watched_exist.sort_unstable_by_key(|&(k, s)| (s, k));
    watched_exist.dedup();
    if !watched_exist.is_empty() {
        let mut sub_of: Vec<Vec<Role>> = filled(meter, count, Vec::new())?;
        for r in 0..count as Role {
            let sups = roles.sup.get(r as usize).map_or(&[][..], Vec::as_slice);
            if tick(1 + sups.len()) {
                return None;
            }
            for &s in sups {
                push(meter, &mut sub_of[s as usize], r)?;
            }
        }
        let mut comp_into: Vec<Vec<Role>> = filled(meter, count, Vec::new())?;
        for row in roles.comp.rows() {
            if tick(1 + row.targets.len()) {
                return None;
            }
            for &t in &row.targets {
                push(meter, &mut comp_into[t as usize], row.right)?;
            }
        }
        for v in &mut comp_into {
            v.sort_unstable();
            v.dedup();
        }
        let mut seen = filled(meter, count, false)?;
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
            push(meter, &mut stack, s)?;
            while let Some(x) = stack.pop() {
                push(meter, &mut reached, x)?;
                let subs = &sub_of[x as usize];
                let comps = &comp_into[x as usize];
                if tick(1 + subs.len() + comps.len()) {
                    return None;
                }
                for &r in subs {
                    if !seen[r as usize] {
                        seen[r as usize] = true;
                        push(meter, &mut stack, r)?;
                    }
                }
                for &r in comps {
                    if !seen[r as usize] {
                        seen[r as usize] = true;
                        push(meter, &mut stack, r)?;
                    }
                }
            }
            reached.sort_unstable();
            for &(k, _) in &watched_exist[i..j] {
                if tick(1 + reached.len()) {
                    return None;
                }
                let tok = exist_token(k, s);
                let key_ref = &keys[k as usize];
                for &r in &reached {
                    push(meter, &mut link_exist[r as usize], tok)?;
                    push(meter, &mut loop_exist[r as usize], tok)?;
                    if key_ref.pass[r as usize] {
                        push(meter, &mut succ_exist[r as usize], tok)?;
                    }
                }
                if key_ref.has_zig {
                    let down_tok = DOWN_BIT | tok;
                    let subs = &sub_of[s as usize];
                    if tick(subs.len()) {
                        return None;
                    }
                    for &r in subs {
                        push(meter, &mut back_exist[r as usize], down_tok)?;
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
    let mut carry = filled(meter, count, false)?;
    let mut read_succ = filled(meter, count, false)?;
    let mut read_pred = filled(meter, count, false)?;
    for r in 0..count as Role {
        if tick(1 + offered.len() + most.len() + keys.len()) {
            return None;
        }
        let below = |r: Role, of: &[Role]| of.iter().any(|&s| roles.sub(r, s));
        let under = below(r, &offered);
        let inv = roles.inv(r);
        carry[r as usize] = under && !below(r, &most) && !inv.is_some_and(|i| below(i, &most));
        read_succ[r as usize] = under;
        read_pred[r as usize] =
            inv.is_some_and(|i| keys.iter().any(|k| k.has_zig && k.pass[i as usize]));
    }
    meter.grow(size_of::<Defer>()).then_some(())?;
    Some(Box::new(Defer {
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
    }))
}

/// When a run defers the states of the automata (F24, "Deferred states of the Horn
/// rules").
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum DeferStates {
    /// the run that starts again after the Horn rules passed their memory budget, the
    /// default
    Retry,
    #[cfg(test)]
    Predict(usize),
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
    #[cfg(test)]
    if matches!(defer_mode(), DeferStates::Predict(_)) {
        return true;
    }
    defer_mode() == DeferStates::Retry
}

#[cfg(test)]
thread_local! {
    /// Whether this thread polls the run's limits for [`absorb`], so that a test can stop a
    /// run there.
    pub(super) static ABSORB_POLLS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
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
    let roots_only = ix.individuals_are_roots_only(stop);
    if let Some(flag) = ix.horn.as_mut().and_then(|h| h.flags.get_mut(TOP as usize)) {
        *flag &= !HornIx::ROOTS_ONLY;
        if roots_only && !ix.nominals.is_empty() {
            *flag |= HornIx::ROOTS_ONLY;
        }
    }
    if !roots_only {
        ix.horn
            .as_mut()
            .expect("a run with the Horn rules")
            .share_successors = false;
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
    let mut global_univs: FxHashSet<(Role, Ex)> = FxHashSet::default();
    let mut stack = vec![TOP];
    let blocks = &ix.horn.as_ref().expect("a run with the Horn rules").blocks;
    while let Some(x) = stack.pop() {
        if !std::mem::replace(&mut global[x as usize], true) {
            let told = ix.told_of(ix.head(x));
            let block = blocks.all_of(x);
            if tick(1 + told.len() + block.len()) {
                return;
            }
            stack.extend(told.iter().copied());
            global_univs.extend(block.iter().copied());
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
        let block = blocks.all_of(e as Ex);
        if tick(1 + told.len() + block.len()) {
            return;
        }
        let mut ok = true;
        for &t in told {
            if !global[t as usize] {
                below[t as usize].push(e as Ex);
                ok &= cand[t as usize];
            }
        }
        if ok && !block.is_empty() {
            for &pair in block {
                if !global_univs.contains(&pair) {
                    ok = false;
                    break;
                }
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
    prepare_sharing(ix);
    let hi = ix.horn.as_mut().expect("a run with the Horn rules");
    for (e, c) in cand.into_iter().enumerate() {
        if c {
            hi.flags[e] |= HornIx::ABSORBED;
        }
    }
    hi.blocks.apply_absorbed(&hi.flags);
}

pub(super) fn prepare_sharing(ix: &mut super::index::Index) {
    let hi = ix.horn.as_mut().expect("a run with the Horn rules");
    hi.share_successors = hi.recursive_existentials
        && ix.universal.is_empty()
        && !ix.roles.any_functional
        && super::saturate::r3s_enabled();
    // The flush computes its own antichain from the original links.
    // Keeping another live list and dominance table would duplicate it.
    hi.dominate &= !hi.share_successors;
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
    /// `stop` every [`POLL_WORK`] steps and once more after the sort. Its scratch is
    /// admitted before allocation and refuses past `limit` bytes.
    #[cfg(test)]
    pub fn final_labels(
        &self,
        limit: Option<usize>,
        stop: &dyn Fn() -> bool,
    ) -> Result<Option<Vec<Role>>, Halt> {
        self.final_labels_admit(
            &mut |bytes| {
                if limit.is_some_and(|l| bytes > l) {
                    Err(Halt::Memory(bytes))
                } else {
                    Ok(())
                }
            },
            stop,
        )
    }

    /// Like [`Self::final_labels`], admitting CSR and output scratch allocations through
    /// `admit` before allocation or growth.
    pub(super) fn final_labels_admit(
        &self,
        admit: &mut dyn FnMut(usize) -> Result<(), Halt>,
        stop: &dyn Fn() -> bool,
    ) -> Result<Option<Vec<Role>>, Halt> {
        let (n, m) = (self.states as usize, self.trans.len());
        if n == 0 {
            return Ok(Some(Vec::new()));
        }
        // CSR scratch allocated upfront with exact capacities:
        // out_off: (n + 1) * 4, back_off: (n + 1) * 4,
        // out_pos: n * 4, back_pos: n * 4,
        // out_edges: m * 4, back_edges: eps_m * 4 (<= m * 4),
        // ends: n, reached: n, stack: n * 4.
        let csr_bytes = (n + 1)
            .saturating_mul(2 * std::mem::size_of::<u32>())
            .saturating_add(n.saturating_mul(3 * std::mem::size_of::<u32>() + 2))
            .saturating_add(m.saturating_mul(2 * std::mem::size_of::<u32>()));
        admit(csr_bytes)?;

        let mut work = 0usize;
        let mut tick = || {
            work += 1;
            if work.is_multiple_of(POLL_WORK) && stop() {
                Err(Halt::Stopped)
            } else {
                Ok(())
            }
        };

        let mut out_off = vec![0u32; n + 1];
        let mut back_off = vec![0u32; n + 1];
        let mut eps_m = 0usize;
        for &(p, l, q) in &self.trans {
            tick()?;
            out_off[p as usize + 1] += 1;
            if l.is_none() {
                back_off[q as usize + 1] += 1;
                eps_m += 1;
            }
        }
        for i in 0..n {
            out_off[i + 1] += out_off[i];
            back_off[i + 1] += back_off[i];
        }
        let mut out_edges = vec![0u32; m];
        let mut back_edges = vec![0u32; eps_m];
        let mut out_pos = out_off[..n].to_vec();
        let mut back_pos = back_off[..n].to_vec();
        for &(p, l, q) in &self.trans {
            tick()?;
            let pi = p as usize;
            out_edges[out_pos[pi] as usize] = q;
            out_pos[pi] += 1;
            if l.is_none() {
                let qi = q as usize;
                back_edges[back_pos[qi] as usize] = p;
                back_pos[qi] += 1;
            }
        }
        let mut ends = vec![false; n];
        let mut stack: Vec<u32> = Vec::with_capacity(n);
        ends[self.end as usize] = true;
        stack.push(self.end);
        while let Some(x) = stack.pop() {
            tick()?;
            let a = back_off[x as usize] as usize;
            let b = back_off[x as usize + 1] as usize;
            for &prev in &back_edges[a..b] {
                tick()?;
                if !std::mem::replace(&mut ends[prev as usize], true) {
                    stack.push(prev);
                }
            }
        }
        if ends[self.start as usize] {
            return Ok(None);
        }
        let mut reached = vec![false; n];
        reached[self.start as usize] = true;
        stack.push(self.start);
        while let Some(x) = stack.pop() {
            tick()?;
            let a = out_off[x as usize] as usize;
            let b = out_off[x as usize + 1] as usize;
            for &next in &out_edges[a..b] {
                tick()?;
                if !std::mem::replace(&mut reached[next as usize], true) {
                    stack.push(next);
                }
            }
        }
        let mut ls: Vec<Role> = Vec::new();
        for &(p, l, q) in &self.trans {
            tick()?;
            if let Some(l) = l
                && reached[p as usize]
                && ends[q as usize]
            {
                if ls.len() == ls.capacity() {
                    let next_cap = ls.capacity().saturating_mul(2).max(4);
                    let ls_bytes = next_cap.saturating_mul(std::mem::size_of::<Role>());
                    admit(csr_bytes.saturating_add(ls_bytes))?;
                    ls.reserve_exact(next_cap - ls.len());
                }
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

    /// Like [`Self::eps_free`], pre-admitting all CSR, ε-closure, and output buffers
    /// through `admit` before allocating/growing and polling `stop` throughout closure,
    /// transition collection, and sorting.
    pub(super) fn eps_free_admit(
        &self,
        admit: &mut dyn FnMut(usize) -> Result<(), Halt>,
        stop: &dyn Fn() -> bool,
    ) -> Result<EpsFree, Halt> {
        use std::mem::size_of;
        let n = self.states as usize;
        let m = self.trans.len();
        let mut work = 0usize;
        let mut tick_n = |steps: usize| -> Result<(), Halt> {
            work = work.saturating_add(steps);
            if work >= POLL_WORK {
                work %= POLL_WORK;
                if stop() {
                    return Err(Halt::Stopped);
                }
            }
            Ok(())
        };
        if stop() {
            return Err(Halt::Stopped);
        }
        let mut eps_m = 0usize;
        let mut lbl_m = 0usize;
        for &(_, l, _) in &self.trans {
            tick_n(1)?;
            if l.is_none() {
                eps_m += 1;
            } else {
                lbl_m += 1;
            }
        }
        // Pre-admit every fixed-size CSR, closure, BFS, and output state buffer upfront:
        // eps_off + lbl_off: 2 * (n + 1) * 4
        // eps_pos + lbl_pos + seen + c_stack + c_out + order: 6 * n * 4
        // id: n * size_of::<Option<u32>>()
        // finals + entered + left: 3 * n
        // eps_edges: eps_m * 4, lbl_edges: lbl_m * size_of::<(Role, u32)>()
        let base_bytes = (n + 1)
            .checked_mul(2 * size_of::<u32>())
            .and_then(|b| {
                b.checked_add(n.checked_mul(6 * size_of::<u32>() + size_of::<Option<u32>>() + 3)?)
            })
            .and_then(|b| b.checked_add(eps_m.checked_mul(size_of::<u32>())?))
            .and_then(|b| b.checked_add(lbl_m.checked_mul(size_of::<(Role, u32)>())?))
            .ok_or(Halt::Memory(usize::MAX))?;
        admit(base_bytes)?;

        let mut eps_off = vec![0u32; n + 1];
        let mut lbl_off = vec![0u32; n + 1];
        for &(p, l, _) in &self.trans {
            tick_n(1)?;
            if l.is_none() {
                eps_off[p as usize + 1] += 1;
            } else {
                lbl_off[p as usize + 1] += 1;
            }
        }
        for i in 0..n {
            tick_n(1)?;
            eps_off[i + 1] += eps_off[i];
            lbl_off[i + 1] += lbl_off[i];
        }
        let mut eps_edges = vec![0u32; eps_m];
        let mut lbl_edges = vec![(0 as Role, 0u32); lbl_m];
        let mut eps_pos = eps_off[..n].to_vec();
        let mut lbl_pos = lbl_off[..n].to_vec();
        for &(p, l, q) in &self.trans {
            tick_n(1)?;
            let pi = p as usize;
            match l {
                None => {
                    eps_edges[eps_pos[pi] as usize] = q;
                    eps_pos[pi] += 1;
                }
                Some(l) => {
                    lbl_edges[lbl_pos[pi] as usize] = (l, q);
                    lbl_pos[pi] += 1;
                }
            }
        }
        drop((eps_pos, lbl_pos));

        let mut seen: Vec<u32> = vec![u32::MAX; n];
        let mut c_stack: Vec<u32> = Vec::with_capacity(n);
        let mut c_out: Vec<u32> = Vec::with_capacity(n);
        let mut id: Vec<Option<u32>> = vec![None; n];
        let mut order: Vec<u32> = Vec::with_capacity(n);
        order.push(self.start);
        id[self.start as usize] = Some(0);
        let mut finals: Vec<bool> = Vec::with_capacity(n);
        let mut trans: Vec<(u32, Role, u32)> = Vec::new();
        let mut trans_bytes = 0usize;
        let mut at = 0usize;
        while at < order.len() {
            tick_n(1)?;
            let p = order[at];
            c_stack.clear();
            c_out.clear();
            c_stack.push(p);
            let mut is_final = false;
            while let Some(x) = c_stack.pop() {
                tick_n(1)?;
                if std::mem::replace(&mut seen[x as usize], p) == p {
                    continue;
                }
                if x == self.end {
                    is_final = true;
                }
                c_out.push(x);
                let a = eps_off[x as usize] as usize;
                let b = eps_off[x as usize + 1] as usize;
                for &next in &eps_edges[a..b] {
                    tick_n(1)?;
                    if seen[next as usize] != p {
                        c_stack.push(next);
                    }
                }
            }
            finals.push(is_final);
            for &x in &c_out {
                let a = lbl_off[x as usize] as usize;
                let b = lbl_off[x as usize + 1] as usize;
                for &(l, q) in &lbl_edges[a..b] {
                    tick_n(1)?;
                    let q_id = *id[q as usize].get_or_insert_with(|| {
                        order.push(q);
                        order.len() as u32 - 1
                    });
                    admit_vec_push(
                        &mut trans,
                        (at as u32, l, q_id),
                        &mut trans_bytes,
                        &mut |extra| {
                            admit(
                                base_bytes
                                    .checked_add(extra)
                                    .ok_or(Halt::Memory(usize::MAX))?,
                            )
                        },
                    )?;
                }
            }
            at += 1;
        }
        drop((
            eps_off, lbl_off, eps_edges, lbl_edges, seen, c_stack, c_out, id,
        ));
        super::dl_rules::sort_polled(&mut trans, &mut tick_n)?;
        let _ = m;
        trans.dedup();
        tick_n(trans.len())?;
        let states = order.len();
        drop(order);
        let mut entered = vec![false; states];
        let mut left = vec![false; states];
        for &(p, _, q) in &trans {
            tick_n(1)?;
            left[p as usize] = true;
            entered[q as usize] = true;
        }
        if stop() {
            return Err(Halt::Stopped);
        }
        Ok(EpsFree {
            states: states as u32,
            start: 0,
            finals,
            trans,
            entered,
            left,
        })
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
/// Shared admission callback for on-demand role automaton construction and
/// `final_labels` scratch, avoiding overlapping borrows across the caller's budget.
trait AutoMeter {
    fn admit(&mut self, extra: usize) -> Result<(), Halt>;
    fn set_rb(&mut self, rb_bytes: usize);
    fn add_aux(&mut self, rb_bytes: usize, added: usize) {
        let _ = (rb_bytes, added);
    }
}

struct LimitAutoMeter {
    limit: Option<usize>,
    held: usize,
}

impl AutoMeter for LimitAutoMeter {
    fn admit(&mut self, extra: usize) -> Result<(), Halt> {
        let live = self.held.saturating_add(extra);
        if self.limit.is_some_and(|l| live > l) {
            Err(Halt::Memory(live))
        } else {
            Ok(())
        }
    }

    fn set_rb(&mut self, rb_bytes: usize) {
        self.held = rb_bytes;
    }
}

struct PairAutoMeter<'a, 'b> {
    budget: &'a mut PairBudget<'b>,
    it: &'a Interner,
    aux_held: usize,
}

impl AutoMeter for PairAutoMeter<'_, '_> {
    fn admit(&mut self, extra: usize) -> Result<(), Halt> {
        self.budget.check(self.it, extra)
    }

    fn set_rb(&mut self, rb_bytes: usize) {
        self.budget
            .set_fixed(rb_bytes.saturating_add(self.aux_held));
    }
}

struct DetachedAutoMeter<'a> {
    budget: &'a mut DetachedBudget,
    it: &'a Interner,
    aux_held: &'a mut usize,
}

impl AutoMeter for DetachedAutoMeter<'_> {
    fn admit(&mut self, extra: usize) -> Result<(), Halt> {
        self.budget.check(self.it, extra)
    }

    fn set_rb(&mut self, rb_bytes: usize) {
        self.budget
            .set_fixed(rb_bytes.saturating_add(*self.aux_held));
    }

    fn add_aux(&mut self, rb_bytes: usize, added: usize) {
        *self.aux_held = self.aux_held.saturating_add(added);
        self.budget
            .set_fixed(rb_bytes.saturating_add(*self.aux_held));
    }
}

#[cfg(test)]
fn ends_in_range(
    rb: &mut RoleBox,
    labels: &mut FxHashMap<Role, Option<Vec<Role>>>,
    told: &[Role],
    tops: &[Role],
    r: Role,
    limit: Option<usize>,
    stop: &dyn Fn() -> bool,
) -> Result<bool, Halt> {
    let mut meter = LimitAutoMeter {
        limit,
        held: rb.retained_bytes(),
    };
    ends_in_range_admit(rb, labels, told, tops, r, &mut meter, stop)
}

#[allow(clippy::too_many_arguments)]
fn ends_in_range_admit(
    rb: &mut RoleBox,
    labels: &mut FxHashMap<Role, Option<Vec<Role>>>,
    told: &[Role],
    tops: &[Role],
    r: Role,
    meter: &mut dyn AutoMeter,
    stop: &dyn Fn() -> bool,
) -> Result<bool, Halt> {
    if tops.contains(&r) {
        return Ok(false);
    }
    // the labels into final states, once for each role whatever its ranges
    if !labels.contains_key(&r) {
        let ls = match rb.autos.get(&r) {
            Some(a) => a.final_labels_admit(&mut |extra| meter.admit(extra), stop)?,
            None => match rb.ensure_auto_admit(r, meter, stop)? {
                true => rb.autos[&r].final_labels_admit(&mut |extra| meter.admit(extra), stop)?,
                false => None,
            },
        };
        let entry_val = ls.filter(|ls| !ls.is_empty());
        let val_bytes = entry_val.as_ref().map_or(0, |v| {
            v.capacity().saturating_mul(std::mem::size_of::<Role>())
        });
        let old_cap = labels.capacity();
        let map_growth = if labels.len() >= old_cap {
            old_cap
                .saturating_mul(2)
                .max(8)
                .saturating_sub(old_cap)
                .saturating_mul(std::mem::size_of::<(Role, Option<Vec<Role>>)>() + 1)
        } else {
            0
        };
        if val_bytes > 0 || map_growth > 0 {
            meter.admit(val_bytes.saturating_add(map_growth))?;
        }
        labels.insert(r, entry_val);
        let actual_map_growth = labels
            .capacity()
            .saturating_sub(old_cap)
            .saturating_mul(std::mem::size_of::<(Role, Option<Vec<Role>>)>() + 1);
        meter.add_aux(
            rb.retained_bytes(),
            val_bytes.saturating_add(actual_map_growth),
        );
    }
    let Some(ls) = labels.get(&r).and_then(|o| o.as_ref()) else {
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

    /// Estimated retained heap bytes of this ε-free automaton.
    pub(super) fn retained_bytes(&self) -> usize {
        self.finals
            .capacity()
            .saturating_add(self.entered.capacity())
            .saturating_add(self.left.capacity())
            .saturating_add(self.trans.capacity().saturating_mul(std::mem::size_of::<(
                u32,
                Role,
                u32,
            )>()))
    }

    /// Like [`Self::reduce`], pre-admitting temporary scratch buffers through `admit`
    /// before allocation and polling `stop` throughout refinement, transition filtering,
    /// and sorting.
    pub(super) fn reduce_admit(
        &mut self,
        covered: bool,
        sub: &dyn Fn(Role, Role) -> bool,
        sub_cost: usize,
        admit: &mut dyn FnMut(usize) -> Result<(), Halt>,
        stop: &dyn Fn() -> bool,
    ) -> Result<(), Halt> {
        let mut work = REDUCE_WORK;
        let mut poll_work = 0usize;
        let mut tick_n = |steps: usize| -> Result<(), Halt> {
            poll_work = poll_work.saturating_add(steps);
            if poll_work >= POLL_WORK {
                poll_work %= POLL_WORK;
                if stop() {
                    return Err(Halt::Stopped);
                }
            }
            Ok(())
        };
        loop {
            let merged = self.merge_alike_admit(&mut work, admit, &mut tick_n)?;
            let dropped = if covered {
                self.drop_covered_admit(sub, sub_cost.max(1), &mut work, admit, &mut tick_n)?
            } else {
                false
            };
            if !merged && !dropped {
                return Ok(());
            }
        }
    }

    fn merge_alike_admit(
        &mut self,
        work: &mut usize,
        admit: &mut dyn FnMut(usize) -> Result<(), Halt>,
        tick_n: &mut impl FnMut(usize) -> Result<(), Halt>,
    ) -> Result<bool, Halt> {
        use std::mem::size_of;
        let n = self.states as usize;
        let m = self.trans.len();
        if !Self::charge(work, n.saturating_add(m)) {
            return Ok(false);
        }
        // Pre-admit CSR `out`, partition arrays, signature hash table, and replacement `trans`.
        let out_bytes = (n + 1)
            .checked_mul(size_of::<u32>())
            .and_then(|b| b.checked_add(n.checked_mul(size_of::<u32>())?))
            .and_then(|b| b.checked_add(m.checked_mul(size_of::<(Role, u32)>())?))
            .ok_or(Halt::Memory(usize::MAX))?;
        let ids_bytes = super::dl_clause::hash_table_grow_bound(
            0,
            0,
            n,
            size_of::<((u32, Vec<(Role, u32)>), u32)>(),
        )
        .ok_or(Halt::Memory(usize::MAX))?;
        let round_bytes = n
            .checked_mul(2 * size_of::<u32>() + size_of::<bool>())
            .and_then(|s| out_bytes.checked_add(s))
            .and_then(|b| b.checked_add(ids_bytes))
            .and_then(|b| b.checked_add(m.checked_mul(size_of::<(Role, u32)>())?))
            .and_then(|b| b.checked_add(m.checked_mul(size_of::<(u32, Role, u32)>())?))
            .ok_or(Halt::Memory(usize::MAX))?;
        admit(round_bytes)?;

        let mut out_off = vec![0u32; n + 1];
        for &(p, _, _) in &self.trans {
            tick_n(1)?;
            out_off[p as usize + 1] += 1;
        }
        for i in 0..n {
            tick_n(1)?;
            out_off[i + 1] += out_off[i];
        }
        let mut out_edges = vec![(0 as Role, 0u32); m];
        let mut out_pos = out_off[..n].to_vec();
        for &(p, l, q) in &self.trans {
            tick_n(1)?;
            let pi = p as usize;
            out_edges[out_pos[pi] as usize] = (l, q);
            out_pos[pi] += 1;
        }
        drop(out_pos);

        let mut round = n;
        for s in 0..n {
            let deg = (out_off[s + 1] - out_off[s]) as usize;
            round = round.saturating_add(deg.saturating_mul(log_steps(deg)));
        }
        if !Self::charge(work, m.saturating_mul(log_steps(m))) {
            return Ok(false);
        }
        let mut block: Vec<u32> = self.finals.iter().map(|&f| f as u32).collect();
        let mut blocks = 0usize;
        loop {
            if !Self::charge(work, round) {
                return Ok(false);
            }
            let mut ids: FxHashMap<(u32, Vec<(Role, u32)>), u32> =
                FxHashMap::with_capacity_and_hasher(n, Default::default());
            let mut next = Vec::with_capacity(n);
            for s in 0..n {
                tick_n(1)?;
                let a = out_off[s] as usize;
                let b = out_off[s + 1] as usize;
                let mut sig: Vec<(Role, u32)> = Vec::with_capacity(b - a);
                for &(l, q) in &out_edges[a..b] {
                    tick_n(1)?;
                    sig.push((l, block[q as usize]));
                }
                super::dl_rules::sort_polled(&mut sig, tick_n)?;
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
        drop((out_off, out_edges));
        if blocks == n {
            return Ok(false);
        }
        let mut finals = vec![false; blocks];
        for s in 0..n {
            tick_n(1)?;
            finals[block[s] as usize] = self.finals[s];
        }
        let mut trans: Vec<(u32, Role, u32)> = Vec::with_capacity(m);
        for &(p, l, q) in &self.trans {
            tick_n(1)?;
            trans.push((block[p as usize], l, block[q as usize]));
        }
        super::dl_rules::sort_polled(&mut trans, tick_n)?;
        trans.dedup();
        tick_n(trans.len())?;
        self.start = block[self.start as usize];
        self.states = blocks as u32;
        self.finals = finals;
        self.trans = trans;
        self.mark();
        Ok(true)
    }

    fn drop_covered_admit(
        &mut self,
        sub: &dyn Fn(Role, Role) -> bool,
        sub_cost: usize,
        work: &mut usize,
        admit: &mut dyn FnMut(usize) -> Result<(), Halt>,
        tick_n: &mut impl FnMut(usize) -> Result<(), Halt>,
    ) -> Result<bool, Halt> {
        use std::mem::size_of;
        let m = self.trans.len();
        if !Self::charge(work, m.saturating_mul(log_steps(m)).saturating_mul(2)) {
            return Ok(false);
        }
        let scratch_bytes = m
            .checked_mul(size_of::<(u32, u32, Role)>() + size_of::<(u32, Role, u32)>())
            .ok_or(Halt::Memory(usize::MAX))?;
        admit(scratch_bytes)?;
        let mut by: Vec<(u32, u32, Role)> = Vec::with_capacity(m);
        for &(p, l, q) in &self.trans {
            tick_n(1)?;
            by.push((p, q, l));
        }
        super::dl_rules::sort_polled(&mut by, tick_n)?;
        let mut pairs = 0usize;
        for g in by.chunk_by(|a, b| (a.0, a.1) == (b.0, b.1)) {
            tick_n(1)?;
            pairs = pairs.saturating_add(g.len().saturating_mul(g.len()));
        }
        if !Self::charge(work, pairs.saturating_mul(sub_cost).saturating_mul(2)) {
            return Ok(false);
        }
        let mut kept: Vec<(u32, Role, u32)> = Vec::with_capacity(m);
        for g in by.chunk_by(|a, b| (a.0, a.1) == (b.0, b.1)) {
            for &(p, q, l) in g {
                tick_n(1)?;
                let mut covered = false;
                for &(_, _, l2) in g {
                    tick_n(1)?;
                    if l2 != l && sub(l, l2) && !(sub(l2, l) && l < l2) {
                        covered = true;
                        break;
                    }
                }
                if !covered {
                    kept.push((p, l, q));
                }
            }
        }
        drop(by);
        if kept.len() == m {
            return Ok(false);
        }
        super::dl_rules::sort_polled(&mut kept, tick_n)?;
        self.trans = kept;
        self.mark();
        Ok(true)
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

const TRANS_BYTES: usize = std::mem::size_of::<(u32, Option<Role>, u32)>();

impl Nfa {
    fn state(&mut self) -> u32 {
        self.states += 1;
        self.states - 1
    }

    /// Adds a copy of `sub` between `from` and `to`, polling `stop` along its transitions.
    /// Caller must pre-admit and reserve space for `2 + sub.trans.len()` transitions so
    /// `self.trans` does not reallocate past the admitted capacity.
    fn embed_polled_reserved(
        &mut self,
        from: u32,
        sub: &Nfa,
        to: u32,
        stop: &dyn Fn() -> bool,
        work: &mut usize,
    ) -> Result<(), Halt> {
        let needed = self
            .trans
            .len()
            .saturating_add(2)
            .saturating_add(sub.trans.len());
        debug_assert!(self.trans.capacity() >= needed);
        let off = self.states;
        self.states += sub.states;
        self.trans.push((from, None, sub.start + off));
        self.trans.push((sub.end + off, None, to));
        for &(a, l, b) in &sub.trans {
            *work += 1;
            if (*work).is_multiple_of(POLL_WORK) && stop() {
                return Err(Halt::Stopped);
            }
            self.trans.push((a + off, l, b + off));
        }
        Ok(())
    }

    fn trans_bytes(&self) -> usize {
        self.trans.capacity().saturating_mul(TRANS_BYTES)
    }
}

/// Helper for growing a `Vec<T>` with exact doubling while admitting the full
/// moving-reallocation overlap peak (`old_cap + new_cap`) through `admit` before
/// allocation, then settling `*scratch` to the live capacity (`new_cap`).
fn admit_vec_push<T>(
    v: &mut Vec<T>,
    value: T,
    scratch: &mut usize,
    admit: &mut dyn FnMut(usize) -> Result<(), Halt>,
) -> Result<(), Halt> {
    if v.len() == v.capacity() {
        let old_cap = v.capacity();
        let next_cap = old_cap
            .checked_mul(2)
            .ok_or(Halt::Memory(usize::MAX))?
            .max(4);
        let new_bytes = next_cap
            .checked_mul(std::mem::size_of::<T>())
            .ok_or(Halt::Memory(usize::MAX))?;
        let peak = scratch
            .checked_add(new_bytes)
            .ok_or(Halt::Memory(usize::MAX))?;
        admit(peak)?;
        v.reserve_exact(next_cap - v.len());
        let actual_delta = v
            .capacity()
            .saturating_sub(old_cap)
            .saturating_mul(std::mem::size_of::<T>());
        *scratch = scratch.saturating_add(actual_delta);
    }
    v.push(value);
    Ok(())
}

/// Helper for ensuring `v` has room for `additional` more items, admitting the full
/// moving-reallocation overlap peak (`old_cap + new_cap`) through `admit` before calling
/// `reserve_exact`, then settling `*scratch` to the live capacity (`new_cap`).
fn admit_vec_reserve<T>(
    v: &mut Vec<T>,
    additional: usize,
    scratch: &mut usize,
    admit: &mut dyn FnMut(usize) -> Result<(), Halt>,
) -> Result<(), Halt> {
    let needed = v
        .len()
        .checked_add(additional)
        .ok_or(Halt::Memory(usize::MAX))?;
    if needed > v.capacity() {
        let old_cap = v.capacity();
        let next_cap = old_cap.saturating_mul(2).max(needed).max(4);
        let new_bytes = next_cap
            .checked_mul(std::mem::size_of::<T>())
            .ok_or(Halt::Memory(usize::MAX))?;
        let peak = scratch
            .checked_add(new_bytes)
            .ok_or(Halt::Memory(usize::MAX))?;
        admit(peak)?;
        v.reserve_exact(next_cap - v.len());
        let actual_delta = v
            .capacity()
            .saturating_sub(old_cap)
            .saturating_mul(std::mem::size_of::<T>());
        *scratch = scratch.saturating_add(actual_delta);
    }
    Ok(())
}

/// Phase of one frame on the iterative postorder workstack of [`RoleBox::ensure_auto_admit`].
enum FramePhase {
    NextChain,
    EmbedBelow {
        t: Role,
    },
    ChainStep {
        idx: usize,
        k: usize,
        end_k: usize,
        cur: u32,
        to: u32,
    },
    EmbedOp {
        idx: usize,
        k: usize,
        end_k: usize,
        cur: u32,
        next: u32,
        to: u32,
        op: Role,
    },
}

struct AutoFrame {
    role: Role,
    a: Nfa,
    chain_idxs: Vec<usize>,
    below: Vec<Role>,
    ci: usize,
    phase: FramePhase,
}

/// The role box of a Horn run: the closure of the role inclusions under inverses, the
/// chains with their mirror images, which roles are simple and the automata.
pub(super) struct RoleBox {
    sup: Vec<Vec<Role>>,
    chains: Vec<(Vec<Role>, Role)>,
    simple: Vec<bool>,
    pub(super) autos: FxHashMap<Role, Nfa>,
    states: usize,
    bytes: usize,
    auto_trans_bytes: usize,
    auto_bytes: usize,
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

    fn autos_table_bytes(&self) -> usize {
        self.autos
            .capacity()
            .saturating_mul(std::mem::size_of::<(Role, Nfa)>() + 1)
    }

    pub(super) fn retained_bytes(&self) -> usize {
        self.bytes.saturating_add(self.auto_bytes)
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
        let pool = it
            .ranges
            .budget
            .as_ref()
            .filter(|b| b.may_refuse() && b.pair_base().is_some())
            .cloned();
        let mut peak_admitted = 0usize;
        Self::new_admit(
            it,
            role_subs,
            chains,
            &mut |bytes| {
                if bytes <= peak_admitted {
                    return Ok(());
                }
                if limit.is_some_and(|l| bytes > l) {
                    return Err(Halt::Memory(bytes));
                }
                if let Some(b) = &pool {
                    let memory = |e: crate::classify::Error| {
                        Halt::Memory(match e {
                            crate::classify::Error::Memory { used, .. } => used,
                            _ => bytes,
                        })
                    };
                    b.charge_scratch(bytes).map_err(memory)?;
                    b.release_scratch(bytes);
                }
                peak_admitted = bytes;
                Ok(())
            },
            stop,
        )
    }

    /// Like [`Self::new`], admitting closure, mirror-chain and scratch allocations
    /// before growth through `admit`.
    pub(super) fn new_admit(
        it: &Interner,
        role_subs: &[(Role, Role)],
        chains: &[(Vec<Role>, Role)],
        admit: &mut dyn FnMut(usize) -> Result<(), Halt>,
        stop: &dyn Fn() -> bool,
    ) -> Result<RoleBox, Halt> {
        let n = it.roles.len();
        let inv_bytes = n.saturating_mul(std::mem::size_of::<Role>());
        let direct_hdr = n.saturating_mul(std::mem::size_of::<Vec<Role>>());
        let mut live = inv_bytes.saturating_add(direct_hdr);
        admit(live)?;
        let inv = inverses(it);
        let mut direct: Vec<Vec<Role>> = vec![Vec::new(); n];
        let mut direct_edges_bytes = 0usize;
        let mut work = 0usize;
        for &(r, s) in role_subs {
            work += 1;
            if work.is_multiple_of(POLL_WORK) && stop() {
                return Err(Halt::Stopped);
            }
            let row = &mut direct[r as usize];
            if row.len() == row.capacity() {
                let old_cap = row.capacity();
                let next_cap = old_cap.saturating_mul(2).max(4);
                let delta = next_cap
                    .saturating_sub(old_cap)
                    .saturating_mul(std::mem::size_of::<Role>());
                admit(live.saturating_add(delta))?;
                row.reserve_exact(next_cap - row.len());
                let actual = row
                    .capacity()
                    .saturating_sub(old_cap)
                    .saturating_mul(std::mem::size_of::<Role>());
                direct_edges_bytes = direct_edges_bytes.saturating_add(actual);
                live = live.saturating_add(actual);
            }
            row.push(s);
        }

        let sup_hdr = n.saturating_mul(std::mem::size_of::<Vec<Role>>());
        live = live.saturating_add(sup_hdr);
        admit(live)?;
        let mut sup: Vec<Vec<Role>> = Vec::with_capacity(n);
        let mut sup_bytes = sup
            .capacity()
            .saturating_mul(std::mem::size_of::<Vec<Role>>());
        live = live.saturating_sub(sup_hdr).saturating_add(sup_bytes);

        let mut stack: Vec<Role> = Vec::new();
        let mut stack_bytes = 0usize;
        for r in 0..n as Role {
            let mut seen: BTreeSet<Role> = BTreeSet::new();
            stack.clear();
            // Admit initial seen entry and stack push.
            let add_seen = super::dl_reduce::btree_set_bytes::<Role>(1);
            admit(live.saturating_add(add_seen))?;
            seen.insert(r);
            let mut seen_bytes = add_seen;
            live = live.saturating_add(add_seen);
            admit_vec_push(&mut stack, r, &mut live, admit)?;
            stack_bytes = stack.capacity().saturating_mul(std::mem::size_of::<Role>());

            while let Some(x) = stack.pop() {
                work += 1;
                if work.is_multiple_of(POLL_WORK) && stop() {
                    return Err(Halt::Stopped);
                }
                for &y in &direct[x as usize] {
                    work += 1;
                    if work.is_multiple_of(POLL_WORK) && stop() {
                        return Err(Halt::Stopped);
                    }
                    if !seen.contains(&y) {
                        let next_seen = super::dl_reduce::btree_set_bytes::<Role>(seen.len() + 1);
                        let delta = next_seen.saturating_sub(seen_bytes);
                        admit(live.saturating_add(delta))?;
                        seen.insert(y);
                        seen_bytes = next_seen;
                        live = live.saturating_add(delta);
                        let before_stack =
                            stack.capacity().saturating_mul(std::mem::size_of::<Role>());
                        admit_vec_push(&mut stack, y, &mut live, admit)?;
                        let after_stack =
                            stack.capacity().saturating_mul(std::mem::size_of::<Role>());
                        stack_bytes =
                            stack_bytes.saturating_add(after_stack.saturating_sub(before_stack));
                    }
                }
            }
            let row_bytes = seen.len().saturating_mul(std::mem::size_of::<Role>());
            admit(live.saturating_add(row_bytes))?;
            let row: Vec<Role> = seen.into_iter().collect();
            let actual_row = row.capacity().saturating_mul(std::mem::size_of::<Role>());
            sup_bytes = sup_bytes.saturating_add(actual_row);
            live = live.saturating_sub(seen_bytes).saturating_add(actual_row);
            sup.push(row);
        }
        drop(stack);
        drop(direct);
        live = live
            .saturating_sub(stack_bytes)
            .saturating_sub(direct_hdr)
            .saturating_sub(direct_edges_bytes);

        let all_cap = chains.len().saturating_mul(2);
        let all_hdr = all_cap.saturating_mul(std::mem::size_of::<(Vec<Role>, Role)>());
        admit(live.saturating_add(all_hdr))?;
        let mut all: Vec<(Vec<Role>, Role)> = Vec::with_capacity(all_cap);
        let mut chains_bytes = all
            .capacity()
            .saturating_mul(std::mem::size_of::<(Vec<Role>, Role)>());
        live = live.saturating_add(chains_bytes);
        for (ops, t) in chains {
            work += 1;
            if work.is_multiple_of(POLL_WORK) && stop() {
                return Err(Halt::Stopped);
            }
            let op_bytes = ops.len().saturating_mul(std::mem::size_of::<Role>());
            admit(live.saturating_add(op_bytes))?;
            let cloned = ops.clone();
            let actual = cloned
                .capacity()
                .saturating_mul(std::mem::size_of::<Role>());
            chains_bytes = chains_bytes.saturating_add(actual);
            live = live.saturating_add(actual);
            all.push((cloned, *t));

            let has_inv_t = inv.get(*t as usize).copied().is_some_and(|i| i != NO_ROLE);
            if has_inv_t
                && ops
                    .iter()
                    .all(|&o| inv.get(o as usize).copied().is_some_and(|i| i != NO_ROLE))
            {
                admit(live.saturating_add(op_bytes))?;
                let mut m = Vec::with_capacity(ops.len());
                for &o in ops.iter().rev() {
                    m.push(inv[o as usize]);
                }
                let actual_m = m.capacity().saturating_mul(std::mem::size_of::<Role>());
                chains_bytes = chains_bytes.saturating_add(actual_m);
                live = live.saturating_add(actual_m);
                all.push((m, inv[*t as usize]));
            }
        }
        drop(inv);
        live = live.saturating_sub(inv_bytes);
        all.sort();
        all.dedup();
        // Recompute exact retained bytes of `all` after dedup.
        let actual_chains_bytes: usize = all
            .capacity()
            .saturating_mul(std::mem::size_of::<(Vec<Role>, Role)>())
            .saturating_add(
                all.iter()
                    .map(|(ops, _)| ops.capacity().saturating_mul(std::mem::size_of::<Role>()))
                    .sum::<usize>(),
            );
        live = live
            .saturating_sub(chains_bytes)
            .saturating_add(actual_chains_bytes);

        admit(live.saturating_add(n))?;
        let mut simple = vec![true; n];
        let simple_bytes = simple.capacity();
        for (_, t) in &all {
            for &s in &sup[*t as usize] {
                simple[s as usize] = false;
            }
        }
        let bytes = sup_bytes
            .saturating_add(actual_chains_bytes)
            .saturating_add(simple_bytes);
        Ok(RoleBox {
            sup,
            chains: all,
            simple,
            autos: FxHashMap::default(),
            states: 0,
            bytes,
            auto_trans_bytes: 0,
            auto_bytes: 0,
        })
    }

    /// Checks whether the normalized role hierarchy admits an acyclic
    /// Horrocks-Kutz-Sattler automaton decomposition without materializing automaton
    /// states. This checks the exact normalized decomposition condition required by
    /// [`Self::ensure_auto`] (every chain for a non-simple equivalence class is
    /// transitive, left-recursive, right-recursive, or non-recursive with strictly lower
    /// non-simple interior dependencies), rather than the stricter OWL 2 DL syntactic
    /// property-ordering restriction.
    #[cfg(test)]
    pub(super) fn is_regular(
        &self,
        limit: Option<usize>,
        stop: &dyn Fn() -> bool,
    ) -> Result<bool, Halt> {
        let base = self.retained_bytes();
        self.is_regular_admit(
            &mut |scratch| {
                let live = base.saturating_add(scratch);
                if limit.is_some_and(|l| live > l) {
                    Err(Halt::Memory(live))
                } else {
                    Ok(())
                }
            },
            stop,
        )
    }

    /// Like [`Self::is_regular`], admitting all temporary scratch allocations before
    /// growth through `admit`.
    pub(super) fn is_regular_admit(
        &self,
        admit: &mut dyn FnMut(usize) -> Result<(), Halt>,
        stop: &dyn Fn() -> bool,
    ) -> Result<bool, Halt> {
        let n = self.simple.len();
        let mut work = 0usize;
        let mut tick = |w: usize| -> Result<(), Halt> {
            let before = work;
            work += w;
            if before / POLL_WORK != work / POLL_WORK && stop() {
                return Err(Halt::Stopped);
            }
            Ok(())
        };
        let mut scratch = 0usize;

        // Canonical minimum representative of each role equivalence class under `equiv`.
        let rep_bytes = n.saturating_mul(std::mem::size_of::<Role>());
        admit(scratch.saturating_add(rep_bytes))?;
        let mut rep: Vec<Role> = vec![0; n];
        scratch =
            scratch.saturating_add(rep.capacity().saturating_mul(std::mem::size_of::<Role>()));
        for r in 0..n as Role {
            tick(1)?;
            let mut canon = r;
            for &s in &self.sup[r as usize] {
                tick(1)?;
                if self.sub(s, r) {
                    canon = s;
                    break;
                }
            }
            rep[r as usize] = canon;
        }

        // Dependency graph on canonical non-simple equivalence classes.
        let deps_hdr = n.saturating_mul(std::mem::size_of::<Vec<Role>>());
        admit(scratch.saturating_add(deps_hdr))?;
        let mut deps: Vec<Vec<Role>> = vec![Vec::new(); n];
        scratch = scratch.saturating_add(
            deps.capacity()
                .saturating_mul(std::mem::size_of::<Vec<Role>>()),
        );

        for (ops, t) in &self.chains {
            tick(1)?;
            if ops.is_empty() {
                return Ok(false);
            }
            let rt = rep[*t as usize];
            for &r in &self.sup[*t as usize] {
                tick(1)?;
                // `sup[*t]` is transitively closed, so every equivalence class above `*t`
                // has its unique canonical representative in `sup[*t]`.
                if rep[r as usize] != r {
                    continue;
                }
                if rt != r {
                    let row = &mut deps[r as usize];
                    tick(row.len().max(1))?;
                    if !row.contains(&rt) {
                        admit_vec_push(row, rt, &mut scratch, admit)?;
                    }
                    continue;
                }
                let len = ops.len();
                let first = rep[ops[0] as usize] == r;
                let last = rep[ops[len - 1] as usize] == r;
                let mid = match (first, last) {
                    (true, true) if len == 2 => continue,
                    (true, true) => return Ok(false),
                    (true, false) => &ops[1..],
                    (false, true) => &ops[..len - 1],
                    (false, false) => &ops[..],
                };
                for &op in mid {
                    tick(1)?;
                    if !self.simple(op) {
                        let v = rep[op as usize];
                        let row = &mut deps[r as usize];
                        tick(row.len().max(1))?;
                        if !row.contains(&v) {
                            admit_vec_push(row, v, &mut scratch, admit)?;
                        }
                    }
                }
            }
        }

        // Iterative 3-color cycle detection over all non-simple canonical classes.
        admit(scratch.saturating_add(n))?;
        let mut color = vec![0u8; n];
        scratch = scratch.saturating_add(color.capacity());
        let mut stack: Vec<(Role, usize)> = Vec::new();
        for start in 0..n as Role {
            tick(1)?;
            if rep[start as usize] != start || self.simple(start) || color[start as usize] != 0 {
                continue;
            }
            color[start as usize] = 1;
            admit_vec_push(&mut stack, (start, 0), &mut scratch, admit)?;
            while let Some((u, idx)) = stack.last_mut() {
                tick(1)?;
                let u = *u;
                if *idx < deps[u as usize].len() {
                    let v = deps[u as usize][*idx];
                    *idx += 1;
                    match color[v as usize] {
                        1 => return Ok(false),
                        0 => {
                            color[v as usize] = 1;
                            admit_vec_push(&mut stack, (v, 0), &mut scratch, admit)?;
                        }
                        _ => {}
                    }
                } else {
                    color[u as usize] = 2;
                    stack.pop();
                }
            }
        }
        Ok(true)
    }

    /// Builds `r`'s automaton on demand into [`Self::autos`], polling `stop` and metering
    /// allocations against `limit`. Returns `Ok(false)` when the role hierarchy is not
    /// regular or the built automata would pass [`MAX_STATES`].
    #[cfg(test)]
    pub(super) fn ensure_auto(
        &mut self,
        r: Role,
        limit: Option<usize>,
        stop: &dyn Fn() -> bool,
    ) -> Result<bool, Halt> {
        let mut meter = LimitAutoMeter {
            limit,
            held: self.retained_bytes(),
        };
        self.ensure_auto_admit(r, &mut meter, stop)
    }

    /// Iterative postorder builder for `r`'s role automaton. Charges workstack, active
    /// frames, transition-vector growth, and `autos` map growth before allocation through
    /// `meter`, updates retained bytes via `meter.set_rb` as each automaton commits, and
    /// charges in-flight states against [`MAX_STATES`] before descending into dependencies.
    fn ensure_auto_admit(
        &mut self,
        root: Role,
        meter: &mut dyn AutoMeter,
        stop: &dyn Fn() -> bool,
    ) -> Result<bool, Halt> {
        self.ensure_auto_seeded(root, &[], meter, stop)
    }

    fn ensure_auto_seeded(
        &mut self,
        root: Role,
        initial_stack: &[Role],
        meter: &mut dyn AutoMeter,
        stop: &dyn Fn() -> bool,
    ) -> Result<bool, Halt> {
        if self.autos.contains_key(&root) {
            return Ok(true);
        }
        let n_roles = self.simple.len();
        let mut work = 0usize;
        let mut scratch = 0usize;
        meter.admit(n_roles)?;
        let mut on_stack = vec![false; n_roles];
        scratch = scratch.saturating_add(on_stack.capacity());
        for &s in initial_stack {
            if let Some(sup_s) = self.sup.get(s as usize) {
                for &eq in sup_s {
                    if self.sub(eq, s) {
                        on_stack[eq as usize] = true;
                    }
                }
            }
        }
        if on_stack.get(root as usize).copied().unwrap_or(false) {
            return Ok(false);
        }

        let mut frames: Vec<AutoFrame> = Vec::new();
        let mut in_flight_states = 0usize;

        let push_frame = |rb: &RoleBox,
                          role: Role,
                          frames: &mut Vec<AutoFrame>,
                          on_stack: &mut [bool],
                          in_flight_states: &mut usize,
                          scratch: &mut usize,
                          work: &mut usize,
                          meter: &mut dyn AutoMeter|
         -> Result<bool, Halt> {
            *work += 1;
            if (*work).is_multiple_of(POLL_WORK) && stop() {
                return Err(Halt::Stopped);
            }
            if on_stack.get(role as usize).copied().unwrap_or(false) {
                return Ok(false);
            }
            if rb
                .states
                .saturating_add(*in_flight_states)
                .saturating_add(2)
                > MAX_STATES
            {
                return Ok(false);
            }
            let mut a = Nfa::default();
            a.start = a.state();
            a.end = a.state();
            admit_vec_push(
                &mut a.trans,
                (a.start, Some(role), a.end),
                scratch,
                &mut |e| meter.admit(e),
            )?;
            let mut chain_idxs: Vec<usize> = Vec::new();
            for (idx, (_, t)) in rb.chains.iter().enumerate() {
                *work += 1;
                if (*work).is_multiple_of(POLL_WORK) && stop() {
                    return Err(Halt::Stopped);
                }
                if rb.sub(*t, role) {
                    admit_vec_push(&mut chain_idxs, idx, scratch, &mut |e| meter.admit(e))?;
                }
            }
            let frame = AutoFrame {
                role,
                a,
                chain_idxs,
                below: Vec::new(),
                ci: 0,
                phase: FramePhase::NextChain,
            };
            admit_vec_push(frames, frame, scratch, &mut |e| meter.admit(e))?;
            if let Some(sup_r) = rb.sup.get(role as usize) {
                for &eq in sup_r {
                    if rb.sub(eq, role) {
                        on_stack[eq as usize] = true;
                    }
                }
            } else if let Some(slot) = on_stack.get_mut(role as usize) {
                *slot = true;
            }
            *in_flight_states = in_flight_states.saturating_add(2);
            Ok(true)
        };

        if !push_frame(
            self,
            root,
            &mut frames,
            &mut on_stack,
            &mut in_flight_states,
            &mut scratch,
            &mut work,
            meter,
        )? {
            return Ok(false);
        }

        while let Some(top) = frames.last_mut() {
            work += 1;
            if work.is_multiple_of(POLL_WORK) && stop() {
                return Err(Halt::Stopped);
            }
            match top.phase {
                FramePhase::NextChain => {
                    if top.ci >= top.chain_idxs.len() {
                        // Frame finished: admit hash-table growth before committing into `self.autos`.
                        let old_map_cap = self.autos.capacity();
                        if self.autos.len() >= old_map_cap {
                            let map_growth = old_map_cap
                                .saturating_mul(2)
                                .max(8)
                                .saturating_sub(old_map_cap)
                                .saturating_mul(std::mem::size_of::<(Role, Nfa)>() + 1);
                            meter.admit(scratch.saturating_add(map_growth))?;
                        }
                        let frame = frames.pop().expect("non-empty workstack");
                        if let Some(sup_r) = self.sup.get(frame.role as usize) {
                            for &eq in sup_r {
                                if self.sub(eq, frame.role) {
                                    on_stack[eq as usize] = false;
                                }
                            }
                        } else if let Some(slot) = on_stack.get_mut(frame.role as usize) {
                            *slot = false;
                        }
                        let trans_bytes = frame.a.trans_bytes();
                        let frame_bufs = trans_bytes
                            .saturating_add(
                                frame
                                    .chain_idxs
                                    .capacity()
                                    .saturating_mul(std::mem::size_of::<usize>()),
                            )
                            .saturating_add(
                                frame
                                    .below
                                    .capacity()
                                    .saturating_mul(std::mem::size_of::<Role>()),
                            );
                        scratch = scratch.saturating_sub(frame_bufs);
                        let frame_states = frame.a.states as usize;
                        in_flight_states = in_flight_states.saturating_sub(frame_states);
                        let new_states = self.states.saturating_add(frame_states);
                        if new_states > MAX_STATES {
                            return Ok(false);
                        }
                        self.states = new_states;
                        self.auto_trans_bytes = self.auto_trans_bytes.saturating_add(trans_bytes);
                        self.autos.insert(frame.role, frame.a);
                        self.auto_bytes = self
                            .autos_table_bytes()
                            .saturating_add(self.auto_trans_bytes);
                        meter.set_rb(self.retained_bytes());
                        continue;
                    }
                    let idx = top.chain_idxs[top.ci];
                    top.ci += 1;
                    let t = self.chains[idx].1;
                    if !self.equiv(t, top.role) {
                        if !top.below.contains(&t) {
                            admit_vec_push(&mut top.below, t, &mut scratch, &mut |e| {
                                meter.admit(e)
                            })?;
                            top.phase = FramePhase::EmbedBelow { t };
                            if !self.autos.contains_key(&t)
                                && !push_frame(
                                    self,
                                    t,
                                    &mut frames,
                                    &mut on_stack,
                                    &mut in_flight_states,
                                    &mut scratch,
                                    &mut work,
                                    meter,
                                )?
                            {
                                return Ok(false);
                            }
                        }
                        continue;
                    }
                    let n = self.chains[idx].0.len();
                    if n == 0 {
                        return Ok(false);
                    }
                    let first = self.equiv(self.chains[idx].0[0], top.role);
                    let last = self.equiv(self.chains[idx].0[n - 1], top.role);
                    match (first, last) {
                        (true, true) if n == 2 => {
                            let (end, start) = (top.a.end, top.a.start);
                            admit_vec_push(
                                &mut top.a.trans,
                                (end, None, start),
                                &mut scratch,
                                &mut |e| meter.admit(e),
                            )?;
                        }
                        (true, true) => return Ok(false),
                        (true, false) => {
                            top.phase = FramePhase::ChainStep {
                                idx,
                                k: 1,
                                end_k: n,
                                cur: top.a.end,
                                to: top.a.end,
                            };
                        }
                        (false, true) => {
                            top.phase = FramePhase::ChainStep {
                                idx,
                                k: 0,
                                end_k: n - 1,
                                cur: top.a.start,
                                to: top.a.start,
                            };
                        }
                        (false, false) => {
                            top.phase = FramePhase::ChainStep {
                                idx,
                                k: 0,
                                end_k: n,
                                cur: top.a.start,
                                to: top.a.end,
                            };
                        }
                    }
                }
                FramePhase::EmbedBelow { t } => {
                    let sub = &self.autos[&t];
                    let add_states = sub.states as usize;
                    if self
                        .states
                        .saturating_add(in_flight_states)
                        .saturating_add(add_states)
                        > MAX_STATES
                    {
                        return Ok(false);
                    }
                    admit_vec_reserve(
                        &mut top.a.trans,
                        2usize.saturating_add(sub.trans.len()),
                        &mut scratch,
                        &mut |e| meter.admit(e),
                    )?;
                    let (start, end) = (top.a.start, top.a.end);
                    top.a
                        .embed_polled_reserved(start, sub, end, stop, &mut work)?;
                    in_flight_states = in_flight_states.saturating_add(add_states);
                    top.phase = FramePhase::NextChain;
                }
                FramePhase::ChainStep {
                    idx,
                    k,
                    end_k,
                    cur,
                    to,
                } => {
                    if k >= end_k {
                        top.phase = FramePhase::NextChain;
                        continue;
                    }
                    let op = self.chains[idx].0[k];
                    let next = if k + 1 == end_k {
                        to
                    } else {
                        if self
                            .states
                            .saturating_add(in_flight_states)
                            .saturating_add(1)
                            > MAX_STATES
                        {
                            return Ok(false);
                        }
                        in_flight_states = in_flight_states.saturating_add(1);
                        top.a.state()
                    };
                    if self.simple(op) {
                        admit_vec_push(
                            &mut top.a.trans,
                            (cur, Some(op), next),
                            &mut scratch,
                            &mut |e| meter.admit(e),
                        )?;
                        top.phase = FramePhase::ChainStep {
                            idx,
                            k: k + 1,
                            end_k,
                            cur: next,
                            to,
                        };
                    } else {
                        top.phase = FramePhase::EmbedOp {
                            idx,
                            k,
                            end_k,
                            cur,
                            next,
                            to,
                            op,
                        };
                        if !self.autos.contains_key(&op)
                            && !push_frame(
                                self,
                                op,
                                &mut frames,
                                &mut on_stack,
                                &mut in_flight_states,
                                &mut scratch,
                                &mut work,
                                meter,
                            )?
                        {
                            return Ok(false);
                        }
                    }
                }
                FramePhase::EmbedOp {
                    idx,
                    k,
                    end_k,
                    cur,
                    next,
                    to,
                    op,
                } => {
                    let sub = &self.autos[&op];
                    let add_states = sub.states as usize;
                    if self
                        .states
                        .saturating_add(in_flight_states)
                        .saturating_add(add_states)
                        > MAX_STATES
                    {
                        return Ok(false);
                    }
                    admit_vec_reserve(
                        &mut top.a.trans,
                        2usize.saturating_add(sub.trans.len()),
                        &mut scratch,
                        &mut |e| meter.admit(e),
                    )?;
                    top.a
                        .embed_polled_reserved(cur, sub, next, stop, &mut work)?;
                    in_flight_states = in_flight_states.saturating_add(add_states);
                    top.phase = FramePhase::ChainStep {
                        idx,
                        k: k + 1,
                        end_k,
                        cur: next,
                        to,
                    };
                }
            }
        }
        Ok(true)
    }

    /// The automaton of a role, whose words are the role paths that imply it, built as
    /// Horrocks, Kutz and Sattler do. `None` when the role inclusions are not regular or
    /// the automata pass [`MAX_STATES`].
    pub(super) fn auto(&mut self, r: Role, stack: &mut [Role]) -> Option<Nfa> {
        let mut meter = LimitAutoMeter {
            limit: None,
            held: 0,
        };
        match self.ensure_auto_seeded(r, stack, &mut meter, &|| false) {
            Ok(true) => self.autos.get(&r).cloned(),
            Ok(false) | Err(_) => None,
        }
    }
}

/// Look up the mirror without interning a new role.
pub(super) fn inverse(it: &Interner, name: &RoleName) -> Option<Role> {
    match name {
        RoleName::Object(p) => it.inverse_role_id(p),
        RoleName::Inverse(p) => it.object_role_id(p),
        _ => None,
    }
}

/// The inverse of each role of the interner, [`NO_ROLE`] for a role without one.
pub fn inverses(it: &Interner) -> Vec<Role> {
    it.roles
        .iter()
        .map(|name| inverse(it, name).unwrap_or(NO_ROLE))
        .collect()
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
    clash: Vec<RoleDisjointGroup>,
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
            + self.clash.capacity() * std::mem::size_of::<RoleDisjointGroup>()
            + self
                .clash
                .iter()
                .map(|g| g.capacity() * std::mem::size_of::<(Role, bool)>())
                .sum::<usize>()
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
        let ax_bytes = if self.limit.is_some() {
            *self.ax_bytes.get_or_insert_with(|| self.ax.bytes())
        } else {
            0
        };
        check_budget_core(
            self.limit,
            ax_bytes,
            &mut self.dt_static_bytes,
            self.fixed_bytes,
            self.accum_bytes,
            self.pool.as_ref(),
            it,
            extra_bytes,
        )
    }

    /// Detaches the immutable borrow of [`Axioms`] once `horn::normalize` begins
    /// mutating `ax`, caching the pre-commit `ax.bytes()` baseline so post-commit
    /// checks continue through the exact same reservation and admission callback.
    fn detach(mut self) -> DetachedBudget {
        let initial_ax_bytes = if self.is_bounded() {
            *self.ax_bytes.get_or_insert_with(|| self.ax.bytes())
        } else {
            0
        };
        DetachedBudget {
            limit: self.limit,
            initial_ax_bytes,
            dt_static_bytes: self.dt_static_bytes,
            fixed_bytes: self.fixed_bytes,
            accum_bytes: self.accum_bytes,
            pool: self.pool,
        }
    }
}

/// Owned continuation of [`PairBudget`] used across the post-commit range-universal
/// checks and [`HornAx`] transfer in [`normalize`].
struct DetachedBudget {
    limit: Option<usize>,
    initial_ax_bytes: usize,
    dt_static_bytes: Option<usize>,
    fixed_bytes: usize,
    accum_bytes: usize,
    pool: Option<std::sync::Arc<super::numeric::Budget>>,
}

impl DetachedBudget {
    fn is_bounded(&self) -> bool {
        self.limit.is_some() || self.pool.is_some()
    }

    fn set_fixed(&mut self, bytes: usize) {
        if self.is_bounded() {
            self.fixed_bytes = bytes;
            self.hold();
        }
    }

    fn set_accum(&mut self, bytes: usize) {
        if self.is_bounded() {
            self.accum_bytes = bytes;
            self.hold();
        }
    }

    fn add_accum(&mut self, bytes: usize) {
        if self.is_bounded() {
            self.accum_bytes = self.accum_bytes.saturating_add(bytes);
            self.hold();
        }
    }

    fn hold(&self) {
        if let Some(b) = &self.pool {
            b.hold_pairs(self.fixed_bytes.saturating_add(self.accum_bytes));
        }
    }

    fn check(&mut self, it: &Interner, extra_bytes: usize) -> Result<(), Halt> {
        if !self.is_bounded() {
            return Ok(());
        }
        check_budget_core(
            self.limit,
            self.initial_ax_bytes,
            &mut self.dt_static_bytes,
            self.fixed_bytes,
            self.accum_bytes,
            self.pool.as_ref(),
            it,
            extra_bytes,
        )
    }
}

#[allow(clippy::too_many_arguments)]
fn check_budget_core(
    limit: Option<usize>,
    ax_bytes: usize,
    dt_static_bytes: &mut Option<usize>,
    fixed_bytes: usize,
    accum_bytes: usize,
    pool: Option<&std::sync::Arc<super::numeric::Budget>>,
    it: &Interner,
    extra_bytes: usize,
) -> Result<(), Halt> {
    let dt_static = *dt_static_bytes.get_or_insert_with(|| it.dt_run_static_bytes());
    let it_bytes = it
        .core_bytes()
        .checked_add(dt_static)
        .and_then(|t| t.checked_add(it.dt_run_memo_bytes()))
        .ok_or(Halt::Memory(usize::MAX))?;
    if let Some(limit) = limit {
        let total = it_bytes
            .checked_add(ax_bytes)
            .and_then(|t| t.checked_add(fixed_bytes))
            .and_then(|t| t.checked_add(accum_bytes))
            .and_then(|t| t.checked_add(extra_bytes));
        match total {
            Some(total) if total <= limit => {}
            Some(total) => return Err(Halt::Memory(total)),
            None => return Err(Halt::Memory(usize::MAX)),
        }
    }
    if let Some(b) = pool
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

struct Norm<'a, 'b> {
    it: &'a mut Interner,
    rb: Option<&'a RoleBox>,
    out: Out,
    budget: Option<&'a mut PairBudget<'b>>,
    stop: &'a dyn Fn() -> bool,
    halt: Option<Halt>,
}

/// Scans a property operand list, resolves each distinct operand once into a [`Role`],
/// builds one normalized [`RoleDisjointGroup`] (multiplicity saturating at 2 after mapping
/// to internal roles), checks the live post-interning memory budget before every allocation,
/// and polls cancellation throughout operand scanning and sorting.
#[allow(clippy::too_many_arguments)]
pub(super) fn emit_role_disjoint_group<T: Eq>(
    ps: &[T],
    it: &mut Interner,
    mut resolve: impl FnMut(&mut Interner, &T) -> Result<Role, Why>,
    existing_out_bytes: usize,
    out_len: usize,
    out_cap: usize,
    mut budget: Option<&mut PairBudget<'_>>,
    stop: &dyn Fn() -> bool,
    halt: &mut Option<Halt>,
) -> Result<Option<RoleDisjointGroup>, Why> {
    let mut entries: RoleDisjointGroup = Vec::new();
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
            let extra = existing_out_bytes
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

    if !normalize_role_disjoint_group(&mut entries) {
        return Ok(None);
    }

    if stop() {
        *halt = Some(Halt::Stopped);
        return Err("cancelled");
    }

    if let Some(b) = budget {
        let group_bytes = entries
            .capacity()
            .saturating_mul(std::mem::size_of::<(Role, bool)>());
        let out_grow_bytes = if out_len == out_cap {
            out_cap
                .saturating_mul(2)
                .max(4)
                .saturating_mul(std::mem::size_of::<RoleDisjointGroup>())
        } else {
            0
        };
        let extra = existing_out_bytes
            .saturating_add(group_bytes)
            .saturating_add(out_grow_bytes);
        if let Err(h) = b.check(it, extra) {
            *halt = Some(h);
            return Err("memory budget exceeded");
        }
    }

    Ok(Some(entries))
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
                // An A witness excludes every non-A witness along this same
                // property. Without an A witness there is no range constraint.
                let pair = taxon_pair(cs, self.stop).map_err(|halt| {
                    self.halt = Some(halt);
                    "cancelled"
                })?;
                if let Some(positive @ C::ObjectSomeValuesFrom(p, a)) = pair {
                    // Both singleton vectors own the same property and boxed filler.
                    // Only the outer constructor differs between the two copies.
                    let mut held = None;
                    if let Some(budget) = self.budget.as_deref_mut().filter(|b| b.is_bounded()) {
                        let heap = super::dl_reduce::ce_retained_bytes_poll(
                            positive,
                            &mut taxon_poll(self.stop),
                        )
                        .map_err(|halt| {
                            self.halt = Some(halt);
                            "cancelled"
                        })?;
                        let copies = size_of::<C>().saturating_add(heap).saturating_mul(2);
                        let extra = self.out.bytes().saturating_add(copies);
                        budget.check(self.it, extra).map_err(|halt| {
                            self.halt = Some(halt);
                            "memory budget exceeded"
                        })?;
                        held = Some(budget.accum_bytes);
                        budget.add_accum(copies);
                    }
                    let result = self.sub(
                        vec![positive.clone()],
                        vec![C::ObjectAllValuesFrom(p.clone(), a.clone())],
                    );
                    if let Some(previous) = held {
                        self.budget.as_deref_mut().unwrap().set_accum(previous);
                    }
                    return result;
                }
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
                self.out.clash.push(role_disjoint_pair(r, i));
                Ok(())
            }
            K::DisjointObjectProperties(ps) => {
                let rb = self.rb;
                let existing_bytes = self.out.bytes();
                let out_len = self.out.clash.len();
                let out_cap = self.out.clash.capacity();
                if let Some(group) = emit_role_disjoint_group(
                    ps.as_slice(),
                    self.it,
                    |it, p| simple_role_in(it, rb, p),
                    existing_bytes,
                    out_len,
                    out_cap,
                    self.budget.as_deref_mut(),
                    self.stop,
                    &mut self.halt,
                )? {
                    self.out.clash.push(group);
                }
                Ok(())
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

/// Check before the first node and every 32 steps of either structural walk.
fn taxon_poll(stop: &dyn Fn() -> bool) -> impl FnMut(usize) -> Result<(), Halt> + '_ {
    let mut work = 32usize;
    move |steps| {
        if work >= 32 {
            if stop() {
                return Err(Halt::Stopped);
            }
            work %= 32;
        }
        work = work.saturating_add(steps);
        Ok(())
    }
}

/// Match the original binary multiset before splitting out repetitions.
fn taxon_pair<'a>(
    cs: &'a Multiset<ClassExpression>,
    stop: &dyn Fn() -> bool,
) -> Result<Option<&'a ClassExpression>, Halt> {
    use ClassExpression as C;
    let [left, right] = cs.as_slice() else {
        return Ok(None);
    };
    let mut poll = taxon_poll(stop);
    for (positive, negative) in [(left, right), (right, left)] {
        if let C::ObjectSomeValuesFrom(p, a) = positive
            && let C::ObjectSomeValuesFrom(q, other) = negative
            && let C::ObjectComplementOf(b) = other.as_ref()
            && p == q
            && super::dl_reduce::class_eq_polled(a, b, &mut || poll(1))?
        {
            return Ok(Some(positive));
        }
    }
    Ok(None)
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
    normalize_inner(axioms, it, ax, limit, stop)
}

fn normalize_inner(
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
    let mut budget = PairBudget::new(limit, ax).pooled(it);
    let mut roles = Out::default();
    let mut role_taken = Vec::new();
    for (i, k) in axioms.iter().enumerate() {
        if !Norm::is_role_axiom(k) {
            continue;
        }
        if budget.is_bounded() {
            budget.check(it, it.scope_axiom_growth(k).unwrap_or(usize::MAX))?;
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
    if budget.is_bounded() {
        budget.add_accum(roles.bytes());
    }
    // the universal role is its own inverse, also when a class expression here is the
    // first to name it, since the role box is built before the class axioms
    let mut names_top = it
        .role_id(&RoleName::Object(ObjectProperty::top()))
        .is_some();
    let mut visits = 0usize;
    for &k in axioms {
        if names_top {
            break;
        }
        crate::model::visit_axiom_entities(k, &mut |entity| {
            visits += 1;
            if visits.is_multiple_of(POLL_WORK) && stop() {
                return Err(Halt::Stopped);
            }
            names_top |= matches!(entity, crate::model::EntityRef::ObjectProperty(p) if p.as_str() == vocab::OWL_TOP_OBJECT_PROPERTY);
            Ok(())
        })?;
    }
    let top_pairs = if names_top { 2usize } else { 0 };
    let base_subs_len = ax
        .role_subs
        .len()
        .saturating_add(roles.role_subs.len())
        .saturating_add(top_pairs);
    let base_subs_bytes = base_subs_len.saturating_mul(std::mem::size_of::<(Role, Role)>());
    budget.check(it, base_subs_bytes)?;
    let mut role_subs: Vec<(Role, Role)> = Vec::with_capacity(base_subs_len);
    role_subs.extend_from_slice(&ax.role_subs);
    role_subs.extend_from_slice(&roles.role_subs);
    if names_top {
        let t = it.role(RoleName::Object(ObjectProperty::top()));
        let ti = it.role(RoleName::Inverse(ObjectProperty::top()));
        role_subs.push((t, ti));
        role_subs.push((ti, t));
    }
    let inv_bytes = it.roles.len().saturating_mul(std::mem::size_of::<Role>());
    let live_role_subs_bytes = role_subs
        .capacity()
        .saturating_mul(std::mem::size_of::<(Role, Role)>());
    budget.check(it, live_role_subs_bytes.saturating_add(inv_bytes))?;
    let inv = inverses(it);
    let mirror_extra = role_subs
        .iter()
        .filter(|&&(r, s)| {
            matches!(
                (inv.get(r as usize), inv.get(s as usize)),
                (Some(&a), Some(&b)) if a != NO_ROLE && b != NO_ROLE
            )
        })
        .count();
    let mirrored_subs_bytes = role_subs
        .len()
        .saturating_add(mirror_extra)
        .max(role_subs.capacity())
        .saturating_mul(std::mem::size_of::<(Role, Role)>());
    budget.check(it, mirrored_subs_bytes.saturating_add(inv_bytes))?;
    role_subs.reserve_exact(mirror_extra);
    {
        let n = role_subs.len();
        for k in 0..n {
            let (r, s) = role_subs[k];
            if let (Some(&a), Some(&b)) = (inv.get(r as usize), inv.get(s as usize))
                && a != NO_ROLE
                && b != NO_ROLE
            {
                role_subs.push((a, b));
            }
        }
        role_subs.sort_unstable();
        role_subs.dedup();
    }
    drop(inv);
    let role_subs_bytes = role_subs
        .capacity()
        .saturating_mul(std::mem::size_of::<(Role, Role)>());
    let total_chains_len = ax.chains.len().saturating_add(roles.chains.len());
    let chains_est_bytes = total_chains_len
        .saturating_mul(std::mem::size_of::<(Vec<Role>, Role)>())
        .saturating_add(
            ax.chains
                .iter()
                .chain(roles.chains.iter())
                .map(|(c, _)| c.len().saturating_mul(std::mem::size_of::<Role>()))
                .sum::<usize>(),
        );
    budget.check(it, role_subs_bytes.saturating_add(chains_est_bytes))?;
    let mut chains: Vec<(Vec<Role>, Role)> = Vec::with_capacity(total_chains_len);
    chains.extend(ax.chains.iter().cloned());
    chains.extend(roles.chains.iter().cloned());
    let chains_tmp_bytes = chains
        .capacity()
        .saturating_mul(std::mem::size_of::<(Vec<Role>, Role)>())
        .saturating_add(
            chains
                .iter()
                .map(|(c, _)| c.capacity().saturating_mul(std::mem::size_of::<Role>()))
                .sum::<usize>(),
        );
    let tmp_role_bytes = role_subs_bytes.saturating_add(chains_tmp_bytes);
    budget.check(it, tmp_role_bytes)?;
    let mut rb = RoleBox::new_admit(
        it,
        &role_subs,
        &chains,
        &mut |extra| budget.check(it, tmp_role_bytes.saturating_add(extra)),
        stop,
    )?;
    drop(chains);
    budget.set_fixed(rb.retained_bytes());
    if !rb.is_regular_admit(
        &mut |extra| budget.check(it, role_subs_bytes.saturating_add(extra)),
        stop,
    )? {
        return Ok(vec![false; axioms.len()]);
    }
    for i in role_taken {
        taken[i] = true;
    }
    roles.role_subs = role_subs;
    if budget.is_bounded() {
        budget.set_accum(roles.bytes());
        budget.check(it, 0)?;
    }
    // the class axioms and the role axioms that need simple roles, which go to `ax` only
    // once one is taken
    let mut class_out: Vec<Out> = Vec::new();
    for (i, k) in axioms.iter().enumerate() {
        if taken[i] || Norm::is_role_axiom(k) {
            continue;
        }
        // Reject matched named `ObjectOneOf` splits before `scope_axiom` so wide
        // enumerations are never cloned into `it.scope_axioms` outside admission.
        let split = super::index::split_named_one_of_polled(k, &mut || {
            if stop() { Err(Halt::Stopped) } else { Ok(()) }
        })?;
        if split.is_some() {
            continue;
        }
        // Only fresh classes need the previous run's scope. A data
        // property range goes straight into the checker without one.
        if !matches!(k, AxiomKind::DataPropertyRange(..)) {
            if budget.is_bounded() {
                budget.check(it, it.scope_axiom_growth(k).unwrap_or(usize::MAX))?;
            }
            let scope = Scope::Horn(it.scope_axiom(k));
            it.begin_scope(scope);
        }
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
    // Build role automata on demand only for non-simple roles whose path languages the
    // accepted rules or range checks actually inspect, before mutating `ax` so a cap or
    // budget halt leaves `ax` unchanged.
    let n_roles = rb.simple.len();
    let inv_bytes = it.roles.len().saturating_mul(std::mem::size_of::<Role>());
    budget.check(it, inv_bytes.saturating_add(n_roles))?;
    let inv = inverses(it);
    let mode = range_universals();
    let tops: Vec<Role> = [
        RoleName::Object(ObjectProperty::top()),
        RoleName::Inverse(ObjectProperty::top()),
    ]
    .iter()
    .filter_map(|n| it.role_id(n))
    .collect();
    let tops_bytes = tops.capacity().saturating_mul(std::mem::size_of::<Role>());
    let mut keep_auto = vec![false; n_roles];
    let keep_auto_bytes = keep_auto.capacity();
    let post_scan_held = inv_bytes
        .saturating_add(tops_bytes)
        .saturating_add(keep_auto_bytes);
    {
        let n_nodes = it.nodes.len();
        budget.check(
            it,
            post_scan_held
                .saturating_add(n_roles)
                .saturating_add(n_nodes),
        )?;
        let mut need_auto = vec![false; n_roles];
        let scan_held = post_scan_held.saturating_add(need_auto.capacity());
        budget.set_fixed(rb.retained_bytes().saturating_add(scan_held));
        let mut mark_need = |r: Role, keep: bool| {
            if (r as usize) < n_roles && !rb.simple(r) && !tops.contains(&r) {
                need_auto[r as usize] = true;
                if keep {
                    keep_auto[r as usize] = true;
                }
            }
        };
        let mut work = 0usize;
        let mut tick = || -> Result<(), Halt> {
            work += 1;
            if work.is_multiple_of(POLL_WORK) && stop() {
                return Err(Halt::Stopped);
            }
            Ok(())
        };

        // 1. Negative existentials `∃r.F` (F != TOP): `index.rs` inspects `inv(r)`.
        let mut neg_seen = vec![false; n_nodes];
        let mut stack: Vec<Ex> = Vec::new();
        let mut walk_scratch = neg_seen.capacity();
        let walk_neg = |root: Ex,
                        stack: &mut Vec<Ex>,
                        neg_seen: &mut [bool],
                        walk_scratch: &mut usize,
                        budget: &mut PairBudget<'_>,
                        mark_need: &mut dyn FnMut(Role, bool),
                        tick: &mut dyn FnMut() -> Result<(), Halt>|
         -> Result<(), Halt> {
            admit_vec_push(stack, root, walk_scratch, &mut |extra| {
                budget.check(it, extra)
            })?;
            while let Some(e) = stack.pop() {
                tick()?;
                let idx = e as usize;
                if idx >= neg_seen.len() || neg_seen[idx] {
                    continue;
                }
                neg_seen[idx] = true;
                match it.nodes[idx] {
                    Node::Conj(a, b) => {
                        admit_vec_push(stack, b, walk_scratch, &mut |extra| {
                            budget.check(it, extra)
                        })?;
                        admit_vec_push(stack, a, walk_scratch, &mut |extra| {
                            budget.check(it, extra)
                        })?;
                    }
                    Node::Exist(r, f) => {
                        if f != TOP
                            && let Some(&i) = inv.get(r as usize)
                            && i != NO_ROLE
                        {
                            mark_need(i, true);
                        }
                        admit_vec_push(stack, f, walk_scratch, &mut |extra| {
                            budget.check(it, extra)
                        })?;
                    }
                    _ => {}
                }
            }
            Ok(())
        };
        for &(a, _) in &ax.subs {
            walk_neg(
                a,
                &mut stack,
                &mut neg_seen,
                &mut walk_scratch,
                &mut budget,
                &mut mark_need,
                &mut tick,
            )?;
        }
        for set in &ax.disjoint {
            for &e in set {
                walk_neg(
                    e,
                    &mut stack,
                    &mut neg_seen,
                    &mut walk_scratch,
                    &mut budget,
                    &mut mark_need,
                    &mut tick,
                )?;
            }
        }
        for k in &ax.keys {
            walk_neg(
                k.class,
                &mut stack,
                &mut neg_seen,
                &mut walk_scratch,
                &mut budget,
                &mut mark_need,
                &mut tick,
            )?;
        }
        for o in &class_out {
            for &(a, _) in &o.subs {
                walk_neg(
                    a,
                    &mut stack,
                    &mut neg_seen,
                    &mut walk_scratch,
                    &mut budget,
                    &mut mark_need,
                    &mut tick,
                )?;
            }
            for set in &o.disjoint {
                for &e in set {
                    walk_neg(
                        e,
                        &mut stack,
                        &mut neg_seen,
                        &mut walk_scratch,
                        &mut budget,
                        &mut mark_need,
                        &mut tick,
                    )?;
                }
            }
            for &e in &o.premises {
                walk_neg(
                    e,
                    &mut stack,
                    &mut neg_seen,
                    &mut walk_scratch,
                    &mut budget,
                    &mut mark_need,
                    &mut tick,
                )?;
            }
        }
        drop(neg_seen);

        // 2. Positive universals `∀r.F`: `index.rs` unfolds `r` when non-simple.
        let mut pos_seen = vec![false; n_nodes];
        let walk_pos = |root: Ex,
                        stack: &mut Vec<Ex>,
                        pos_seen: &mut [bool],
                        walk_scratch: &mut usize,
                        budget: &mut PairBudget<'_>,
                        mark_need: &mut dyn FnMut(Role, bool),
                        tick: &mut dyn FnMut() -> Result<(), Halt>|
         -> Result<(), Halt> {
            admit_vec_push(stack, root, walk_scratch, &mut |extra| {
                budget.check(it, extra)
            })?;
            while let Some(e) = stack.pop() {
                tick()?;
                let idx = e as usize;
                if idx >= pos_seen.len() || pos_seen[idx] {
                    continue;
                }
                pos_seen[idx] = true;
                match it.nodes[idx] {
                    Node::Conj(a, b) => {
                        admit_vec_push(stack, b, walk_scratch, &mut |extra| {
                            budget.check(it, extra)
                        })?;
                        admit_vec_push(stack, a, walk_scratch, &mut |extra| {
                            budget.check(it, extra)
                        })?;
                    }
                    Node::Exist(_, f) => {
                        admit_vec_push(stack, f, walk_scratch, &mut |extra| {
                            budget.check(it, extra)
                        })?;
                    }
                    Node::Forall(r, f) => {
                        if !it.made_by_automaton(e) {
                            mark_need(r, true);
                        }
                        admit_vec_push(stack, f, walk_scratch, &mut |extra| {
                            budget.check(it, extra)
                        })?;
                    }
                    _ => {}
                }
            }
            Ok(())
        };
        for &(_, b) in &ax.subs {
            walk_pos(
                b,
                &mut stack,
                &mut pos_seen,
                &mut walk_scratch,
                &mut budget,
                &mut mark_need,
                &mut tick,
            )?;
        }
        for &(_, c) in &ax.ranges {
            walk_pos(
                c,
                &mut stack,
                &mut pos_seen,
                &mut walk_scratch,
                &mut budget,
                &mut mark_need,
                &mut tick,
            )?;
        }
        for o in &class_out {
            for &(_, b) in &o.subs {
                walk_pos(
                    b,
                    &mut stack,
                    &mut pos_seen,
                    &mut walk_scratch,
                    &mut budget,
                    &mut mark_need,
                    &mut tick,
                )?;
            }
            for &(_, c) in &o.ranges {
                walk_pos(
                    c,
                    &mut stack,
                    &mut pos_seen,
                    &mut walk_scratch,
                    &mut budget,
                    &mut mark_need,
                    &mut tick,
                )?;
            }
        }
        drop((pos_seen, stack));

        // 3. Range constraints (and domains `∃r.⊤ ⊑ C` translated to ranges on `r⁻`).
        //    Needed for `ends_in_range`; kept in `h.autos` only if uncovered (`!skip`).
        let inspect_ranges = match mode {
            RangeUniversals::Covered => true,
            #[cfg(test)]
            RangeUniversals::Keep => true,
            #[cfg(test)]
            RangeUniversals::Drop => false,
        };
        if inspect_ranges {
            for &(r, _) in &ax.ranges {
                tick()?;
                mark_need(r, false);
            }
            for &(a, _) in &ax.subs {
                tick()?;
                if let Node::Exist(r, TOP) = it.nodes[a as usize]
                    && let Some(&i) = inv.get(r as usize)
                    && i != NO_ROLE
                {
                    mark_need(i, false);
                }
            }
            for o in &class_out {
                for &(r, _) in &o.ranges {
                    tick()?;
                    mark_need(r, false);
                }
                for &(a, _) in &o.subs {
                    tick()?;
                    if let Node::Exist(r, TOP) = it.nodes[a as usize]
                        && let Some(&i) = inv.get(r as usize)
                        && i != NO_ROLE
                    {
                        mark_need(i, false);
                    }
                }
            }
        }

        for (r, &need) in need_auto.iter().enumerate() {
            if !need {
                continue;
            }
            let mut meter = PairAutoMeter {
                budget: &mut budget,
                it,
                aux_held: scan_held,
            };
            if !rb.ensure_auto_admit(r as Role, &mut meter, stop)? {
                return Ok(vec![false; axioms.len()]);
            }
        }
    }
    budget.set_fixed(rb.retained_bytes().saturating_add(post_scan_held));
    let clash_sources = class_out.iter().filter(|o| !o.clash.is_empty()).count();
    let total_clash: usize = class_out.iter().map(|o| o.clash.len()).sum();
    let dt_sources = class_out
        .iter()
        .filter(|o| !o.dt_disjoint.is_empty())
        .count();
    let total_dt_disjoint: usize = class_out.iter().map(|o| o.dt_disjoint.len()).sum();
    let pair_size = std::mem::size_of::<(Role, Role)>();
    let clash_extra = if clash_sources > 1 {
        total_clash.saturating_mul(std::mem::size_of::<RoleDisjointGroup>())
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
    let mut post = budget.detach();
    let initial_ax_bytes = post.initial_ax_bytes;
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
    let sync_post_accum = |post: &mut DetachedBudget, ax: &Axioms, h: &HornAx| {
        if post.is_bounded() {
            let clash_inner: usize = h
                .clash
                .iter()
                .map(|g| {
                    g.capacity()
                        .saturating_mul(std::mem::size_of::<(Role, bool)>())
                })
                .sum();
            let h_bytes = h
                .clash
                .capacity()
                .saturating_mul(std::mem::size_of::<RoleDisjointGroup>())
                .saturating_add(clash_inner)
                .saturating_add(h.premises.capacity().saturating_mul(4));
            let delta = ax
                .bytes()
                .saturating_add(h_bytes)
                .saturating_sub(initial_ax_bytes);
            post.set_accum(delta);
        }
    };
    sync_post_accum(&mut post, ax, &h);
    // a domain of r is a range of r⁻, which the successors of r⁻ take at once
    let mut domains: Vec<(Role, Ex)> = Vec::new();
    let mut dom_scratch = 0usize;
    for &(a, c) in &ax.subs {
        if let Node::Exist(r, TOP) = it.nodes[a as usize]
            && let Some(&i) = inv.get(r as usize)
            && i != NO_ROLE
        {
            admit_vec_push(&mut domains, (i, c), &mut dom_scratch, &mut |extra| {
                post.check(it, extra)
            })?;
        }
    }
    if !domains.is_empty() {
        let needed = ax.ranges.len().saturating_add(domains.len());
        if needed > ax.ranges.capacity() {
            let grow_bytes = needed
                .saturating_sub(ax.ranges.capacity())
                .saturating_mul(std::mem::size_of::<(Role, Ex)>());
            post.check(it, dom_scratch.saturating_add(grow_bytes))?;
            ax.ranges.reserve_exact(domains.len());
        }
        ax.ranges.extend(domains);
        sync_post_accum(&mut post, ax, &h);
    }
    // a range of a role that a chain reaches holds along the chain's paths too, unless the
    // ranges of the links that end every such path give it already (roadmap item 693)
    let mut ranges: Vec<(Role, Ex)> = Vec::new();
    let mut aux_held = post_scan_held;
    let mut range_scratch = 0usize;
    for &(r, c) in &ax.ranges {
        if !rb.simple(r) {
            admit_vec_push(&mut ranges, (r, c), &mut range_scratch, &mut |extra| {
                post.check(it, extra)
            })?;
        }
    }
    aux_held = aux_held.saturating_add(range_scratch);
    post.set_fixed(rb.retained_bytes().saturating_add(aux_held));
    // a range told twice, such as a range of r and a domain of r⁻, is one universal
    ranges.sort_unstable();
    ranges.dedup();
    // the roles with each told range, so that a label's test reads only those of its filler
    let mut by_filler: FxHashMap<Ex, Vec<Role>> = FxHashMap::default();
    let mut filler_scratch = 0usize;
    for &(l, c) in &ax.ranges {
        if !by_filler.contains_key(&c) {
            let old_map_cap = by_filler.capacity();
            if by_filler.len() >= old_map_cap {
                let grow = old_map_cap
                    .saturating_mul(2)
                    .max(8)
                    .saturating_sub(old_map_cap)
                    .saturating_mul(std::mem::size_of::<(Ex, Vec<Role>)>() + 1);
                post.check(it, filler_scratch.saturating_add(grow))?;
            }
            by_filler.insert(c, Vec::new());
            let map_delta = by_filler
                .capacity()
                .saturating_sub(old_map_cap)
                .saturating_mul(std::mem::size_of::<(Ex, Vec<Role>)>() + 1);
            filler_scratch = filler_scratch.saturating_add(map_delta);
        }
        let entry = by_filler.get_mut(&c).expect("inserted above");
        admit_vec_push(entry, l, &mut filler_scratch, &mut |extra| {
            post.check(it, extra)
        })?;
    }
    aux_held = aux_held.saturating_add(filler_scratch);
    post.set_fixed(rb.retained_bytes().saturating_add(aux_held));

    let push_sub = |ax: &mut Axioms,
                    post: &mut DetachedBudget,
                    it: &Interner,
                    pair: (Ex, Ex)|
     -> Result<(), Halt> {
        let old_subs_cap = ax.subs.capacity();
        if ax.subs.len() == old_subs_cap {
            let next_cap = old_subs_cap.saturating_mul(2).max(4);
            let grow = next_cap
                .saturating_sub(old_subs_cap)
                .saturating_mul(std::mem::size_of::<(Ex, Ex)>());
            post.check(it, grow)?;
        }
        ax.subs.push(pair);
        let cap_delta = ax
            .subs
            .capacity()
            .saturating_sub(old_subs_cap)
            .saturating_mul(std::mem::size_of::<(Ex, Ex)>());
        if cap_delta > 0 {
            post.add_accum(cap_delta);
        }
        Ok(())
    };
    let longest_sup = rb.sup.iter().map(Vec::len).max().unwrap_or(0);
    let sub_cost = log_steps(longest_sup);
    let mut labels: FxHashMap<Role, Option<Vec<Role>>> = FxHashMap::default();
    let mut group_start = 0usize;
    while group_start < ranges.len() {
        if group_start.is_multiple_of(64) && stop() {
            return Err(Halt::Stopped);
        }
        let r = ranges[group_start].0;
        let mut group_end = group_start + 1;
        while group_end < ranges.len() && ranges[group_end].0 == r {
            group_end += 1;
        }
        let group = &ranges[group_start..group_end];
        group_start = group_end;

        let group_bytes = group
            .len()
            .checked_mul(std::mem::size_of::<Ex>())
            .ok_or(Halt::Memory(usize::MAX))?;
        post.check(it, group_bytes)?;
        let mut eager: Vec<Ex> = Vec::new();
        let mut uncovered: Vec<Ex> = Vec::new();
        let mut group_scratch = 0usize;
        match mode {
            #[cfg(test)]
            RangeUniversals::Drop => {
                h.ranges_covered += group.len();
                continue;
            }
            #[cfg(test)]
            RangeUniversals::Keep => {
                for (i, &(_, c)) in group.iter().enumerate() {
                    if i.is_multiple_of(64) && stop() {
                        return Err(Halt::Stopped);
                    }
                    admit_vec_push(&mut eager, c, &mut group_scratch, &mut |extra| {
                        post.check(it, extra)
                    })?;
                }
            }
            RangeUniversals::Covered => {
                for (i, &(_, c)) in group.iter().enumerate() {
                    if i % 64 == 63 && stop() {
                        return Err(Halt::Stopped);
                    }
                    if c == TOP || tops.contains(&r) {
                        admit_vec_push(&mut eager, c, &mut group_scratch, &mut |extra| {
                            post.check(it, extra)
                        })?;
                        continue;
                    }
                    let told = by_filler.get(&c).map_or(&[][..], |v| v.as_slice());
                    let mut meter = DetachedAutoMeter {
                        budget: &mut post,
                        it,
                        aux_held: &mut aux_held,
                    };
                    let skip = ends_in_range_admit(
                        &mut rb,
                        &mut labels,
                        told,
                        &tops,
                        r,
                        &mut meter,
                        stop,
                    )?;
                    if skip {
                        h.ranges_covered += 1;
                    } else if labels.get(&r).and_then(|o| o.as_ref()).is_none() {
                        // Empty-word or missing automaton: preserve eager translation.
                        admit_vec_push(&mut eager, c, &mut group_scratch, &mut |extra| {
                            post.check(it, extra)
                        })?;
                    } else {
                        admit_vec_push(&mut uncovered, c, &mut group_scratch, &mut |extra| {
                            post.check(it, extra)
                        })?;
                    }
                }
            }
        }
        let base_fixed = rb.retained_bytes().saturating_add(aux_held);
        post.set_fixed(base_fixed.saturating_add(group_scratch));
        let eager_res: Result<(), Halt> = (|| {
            for (i, c) in eager.into_iter().enumerate() {
                if i.is_multiple_of(64) && stop() {
                    return Err(Halt::Stopped);
                }
                if let Some(slot) = keep_auto.get_mut(r as usize)
                    && !tops.contains(&r)
                {
                    *slot = true;
                }
                let node_grow = it
                    .node_growth_checked(&Node::Forall(r, c))
                    .ok_or(Halt::Memory(usize::MAX))?;
                post.check(it, node_grow)?;
                let e = it.node(Node::Forall(r, c));
                push_sub(ax, &mut post, it, (TOP, e))?;
            }
            Ok(())
        })();
        if let Err(err) = eager_res {
            post.set_fixed(base_fixed);
            return Err(err);
        }
        if !uncovered.is_empty() {
            let unc_bytes = uncovered
                .capacity()
                .saturating_mul(std::mem::size_of::<Ex>());
            post.set_fixed(base_fixed.saturating_add(unc_bytes));
            let res = emit_uncovered_range_auto(
                r,
                &uncovered,
                &rb,
                &by_filler,
                &tops,
                sub_cost,
                &mut keep_auto,
                ax,
                it,
                &mut post,
                base_fixed.saturating_add(unc_bytes),
                &push_sub,
                stop,
            );
            post.set_fixed(base_fixed);
            res?;
        } else {
            post.set_fixed(base_fixed);
        }
    }
    sync_post_accum(&mut post, ax, &h);
    h.taken = taken.iter().filter(|t| **t).count();
    rb.autos
        .retain(|&r, _| keep_auto.get(r as usize).copied().unwrap_or(false));
    h.autos = std::mem::take(&mut rb.autos);
    drop((rb, labels, by_filler, keep_auto, inv, tops));
    post.set_fixed(0);
    ax.horn = Some(Box::new(h));
    if post.is_bounded() {
        let retained_delta = ax.bytes().saturating_sub(initial_ax_bytes);
        post.set_accum(retained_delta);
        post.check(it, 0)?;
    }
    Ok(taken)
}

/// Emits the pruned per-label uncovered range automaton for role `r` and fillers `uncovered`,
/// pre-admitting ε-closure, reduction, `label_uncovered`, `outputs`, reachability/pruning
/// scratch, and interner/rule emission against `post` before allocation, and polling `stop`
/// across every loop and sort. The caller resets `post.set_fixed` on exit or error.
#[allow(clippy::too_many_arguments)]
fn emit_uncovered_range_auto(
    r: Role,
    uncovered: &[Ex],
    rb: &RoleBox,
    by_filler: &FxHashMap<Ex, Vec<Role>>,
    tops: &[Role],
    sub_cost: usize,
    keep_auto: &mut [bool],
    ax: &mut Axioms,
    it: &mut Interner,
    post: &mut DetachedBudget,
    base_fixed: usize,
    push_sub: &impl Fn(&mut Axioms, &mut DetachedBudget, &Interner, (Ex, Ex)) -> Result<(), Halt>,
    stop: &dyn Fn() -> bool,
) -> Result<(), Halt> {
    use std::mem::size_of;
    let mut temp_held = 0usize;
    let sync = |post: &mut DetachedBudget, temp_held: usize| {
        post.set_fixed(base_fixed.saturating_add(temp_held));
    };
    let mut work = 0usize;
    let mut tick_n = |steps: usize| -> Result<(), Halt> {
        work = work.saturating_add(steps);
        if work >= POLL_WORK {
            work %= POLL_WORK;
            if stop() {
                return Err(Halt::Stopped);
            }
        }
        Ok(())
    };
    let nfa = rb
        .autos
        .get(&r)
        .expect("range automaton ensured by ends_in_range_admit");
    let mut a = nfa.eps_free_admit(&mut |extra| post.check(it, extra), stop)?;
    let mut a_bytes = a.retained_bytes();
    temp_held = temp_held.saturating_add(a_bytes);
    sync(post, temp_held);

    let mut has_top_label = false;
    for &(_, l, _) in &a.trans {
        tick_n(1)?;
        if tops.contains(&l) {
            has_top_label = true;
            break;
        }
    }
    if a.finals.get(a.start as usize).copied().unwrap_or(false) || has_top_label {
        // Preserve eager translation for empty-word and universal-role cases.
        drop(a);
        temp_held = temp_held.saturating_sub(a_bytes);
        sync(post, temp_held);
        for &c in uncovered {
            tick_n(1)?;
            if let Some(slot) = keep_auto.get_mut(r as usize)
                && !tops.contains(&r)
            {
                *slot = true;
            }
            let node_grow = it
                .node_growth_checked(&Node::Forall(r, c))
                .ok_or(Halt::Memory(usize::MAX))?;
            post.check(it, node_grow)?;
            let e = it.node(Node::Forall(r, c));
            push_sub(ax, post, it, (TOP, e))?;
        }
        return Ok(());
    }
    if reduction() > 0 {
        a.reduce_admit(
            reduction() > 1,
            &|x, y| rb.sub(x, y),
            sub_cost,
            &mut |extra| post.check(it, extra),
            stop,
        )?;
        let new_a_bytes = a.retained_bytes();
        temp_held = temp_held
            .saturating_sub(a_bytes)
            .saturating_add(new_a_bytes);
        a_bytes = new_a_bytes;
        sync(post, temp_held);
    }

    let n = a.states as usize;
    let m = a.trans.len();
    // Separate required outputs `(u, l, c)` per uncovered filler on transitions into
    // accepting states whose last-link certificate fails on `l`.
    let mut label_uncovered: FxHashMap<Role, Vec<Ex>> = FxHashMap::default();
    let mut lu_bytes = 0usize;
    let mut outputs: Vec<(u32, Role, Ex)> = Vec::new();
    let mut outputs_bytes = 0usize;
    for &(u, l, v) in &a.trans {
        tick_n(1)?;
        if !a.finals[v as usize] {
            continue;
        }
        if !label_uncovered.contains_key(&l) {
            let is_top = tops.contains(&l);
            let mut needed: Vec<Ex> = Vec::new();
            let mut needed_bytes = 0usize;
            for &c in uncovered {
                tick_n(1)?;
                let covered = if is_top {
                    false
                } else {
                    let told = by_filler.get(&c).map_or(&[][..], |v| v.as_slice());
                    let mut found = false;
                    for &l2 in told {
                        tick_n(1)?;
                        if rb.sub(l, l2) {
                            found = true;
                            break;
                        }
                    }
                    found
                };
                if !covered {
                    admit_vec_push(&mut needed, c, &mut needed_bytes, &mut |extra| {
                        post.check(it, extra)
                    })?;
                }
            }
            let old_map_cap = label_uncovered.capacity();
            let old_map_bytes = super::dl_clause::checked_hash_table_bytes(
                old_map_cap,
                size_of::<(Role, Vec<Ex>)>(),
            )
            .ok_or(Halt::Memory(usize::MAX))?;
            let map_grow = super::dl_clause::hash_table_grow_bound(
                label_uncovered.len(),
                old_map_cap,
                1,
                size_of::<(Role, Vec<Ex>)>(),
            )
            .ok_or(Halt::Memory(usize::MAX))?;
            if map_grow > 0 || needed_bytes > 0 {
                post.check(
                    it,
                    needed_bytes
                        .checked_add(map_grow)
                        .ok_or(Halt::Memory(usize::MAX))?,
                )?;
            }
            label_uncovered.insert(l, needed);
            let new_map_bytes = super::dl_clause::checked_hash_table_bytes(
                label_uncovered.capacity(),
                size_of::<(Role, Vec<Ex>)>(),
            )
            .ok_or(Halt::Memory(usize::MAX))?;
            let actual_map_delta = new_map_bytes.saturating_sub(old_map_bytes);
            let added = needed_bytes.saturating_add(actual_map_delta);
            lu_bytes = lu_bytes.saturating_add(added);
            temp_held = temp_held.saturating_add(added);
            sync(post, temp_held);
        }
        let cs = label_uncovered.get(&l).expect("inserted above").as_slice();
        for &c in cs {
            tick_n(1)?;
            let prev_out = outputs_bytes;
            admit_vec_push(&mut outputs, (u, l, c), &mut outputs_bytes, &mut |extra| {
                // `temp_held` already holds `prev_out`, so subtracting `prev_out` from
                // `extra` (`prev_out + new_cap`) checks the full `old_cap + new_cap`
                // overlap peak during reallocation without double-counting `old_cap`.
                post.check(it, extra.saturating_sub(prev_out))
            })?;
            if outputs_bytes > prev_out {
                temp_held = temp_held.saturating_add(outputs_bytes - prev_out);
                sync(post, temp_held);
            }
        }
    }
    drop(label_uncovered);
    temp_held = temp_held.saturating_sub(lu_bytes);
    sync(post, temp_held);

    super::dl_rules::sort_polled(&mut outputs, &mut tick_n)?;
    outputs.dedup();
    tick_n(outputs.len())?;
    if outputs.is_empty() {
        return Ok(());
    }

    // Reverse reachability using CSR buffers: states that can reach at least one required
    // output, preserving continuations even across covered accepting transitions.
    let rev_csr_bytes = (n + 1)
        .checked_mul(size_of::<u32>())
        .and_then(|b| b.checked_add(n.checked_mul(size_of::<u32>())?))
        .and_then(|b| b.checked_add(m.checked_mul(size_of::<u32>())?))
        .ok_or(Halt::Memory(usize::MAX))?;
    let reach_stack_bytes = n
        .checked_mul(size_of::<bool>() + size_of::<u32>())
        .ok_or(Halt::Memory(usize::MAX))?;
    let rev_total = rev_csr_bytes
        .checked_add(reach_stack_bytes)
        .ok_or(Halt::Memory(usize::MAX))?;
    post.check(it, rev_total)?;
    temp_held = temp_held.saturating_add(rev_total);
    sync(post, temp_held);

    let mut rev_off = vec![0u32; n + 1];
    for &(_, _, v) in &a.trans {
        tick_n(1)?;
        rev_off[v as usize + 1] += 1;
    }
    for i in 0..n {
        tick_n(1)?;
        rev_off[i + 1] += rev_off[i];
    }
    let mut rev_edges = vec![0u32; m];
    let mut rev_pos = rev_off[..n].to_vec();
    for &(u, _, v) in &a.trans {
        tick_n(1)?;
        let vi = v as usize;
        rev_edges[rev_pos[vi] as usize] = u;
        rev_pos[vi] += 1;
    }
    drop(rev_pos);
    let mut can_reach_output = vec![false; n];
    let mut stack: Vec<u32> = Vec::with_capacity(n);
    for &(u, _, _) in &outputs {
        tick_n(1)?;
        if !std::mem::replace(&mut can_reach_output[u as usize], true) {
            stack.push(u);
        }
    }
    while let Some(q) = stack.pop() {
        tick_n(1)?;
        let start = rev_off[q as usize] as usize;
        let end = rev_off[q as usize + 1] as usize;
        for &p in &rev_edges[start..end] {
            tick_n(1)?;
            if !std::mem::replace(&mut can_reach_output[p as usize], true) {
                stack.push(p);
            }
        }
    }
    drop((rev_off, rev_edges));
    temp_held = temp_held.saturating_sub(rev_csr_bytes);
    sync(post, temp_held);

    // Forward reachability from start along transitions whose target can reach an uncovered
    // output: prunes dead prefix states while keeping every productive continuation.
    let mut fwd_m = 0usize;
    for &(_, _, v) in &a.trans {
        tick_n(1)?;
        if can_reach_output[v as usize] {
            fwd_m += 1;
        }
    }
    let fwd_csr_bytes = (n + 1)
        .checked_mul(size_of::<u32>())
        .and_then(|b| b.checked_add(n.checked_mul(size_of::<u32>())?))
        .and_then(|b| b.checked_add(fwd_m.checked_mul(size_of::<(Role, u32)>())?))
        .ok_or(Halt::Memory(usize::MAX))?;
    let fwd_reach_bytes = n;
    let fwd_total = fwd_csr_bytes
        .checked_add(fwd_reach_bytes)
        .ok_or(Halt::Memory(usize::MAX))?;
    post.check(it, fwd_total)?;
    temp_held = temp_held.saturating_add(fwd_total);
    sync(post, temp_held);

    let mut fwd_off = vec![0u32; n + 1];
    for &(u, _, v) in &a.trans {
        tick_n(1)?;
        if can_reach_output[v as usize] {
            fwd_off[u as usize + 1] += 1;
        }
    }
    for i in 0..n {
        tick_n(1)?;
        fwd_off[i + 1] += fwd_off[i];
    }
    let mut fwd_edges = vec![(0 as Role, 0u32); fwd_m];
    let mut fwd_pos = fwd_off[..n].to_vec();
    for &(u, l, v) in &a.trans {
        tick_n(1)?;
        if can_reach_output[v as usize] {
            let ui = u as usize;
            fwd_edges[fwd_pos[ui] as usize] = (l, v);
            fwd_pos[ui] += 1;
        }
    }
    drop(fwd_pos);
    let mut forward_reachable = vec![false; n];
    if can_reach_output[a.start as usize] {
        forward_reachable[a.start as usize] = true;
        stack.push(a.start);
        while let Some(u) = stack.pop() {
            tick_n(1)?;
            let start = fwd_off[u as usize] as usize;
            let end = fwd_off[u as usize + 1] as usize;
            for &(_, v) in &fwd_edges[start..end] {
                tick_n(1)?;
                if !std::mem::replace(&mut forward_reachable[v as usize], true) {
                    stack.push(v);
                }
            }
        }
    }
    let a_start = a.start;
    drop((can_reach_output, stack, a));
    temp_held = temp_held
        .saturating_sub(reach_stack_bytes)
        .saturating_sub(a_bytes);
    sync(post, temp_held);

    let mut kept_m = 0usize;
    for u in 0..n {
        tick_n(1)?;
        if forward_reachable[u] {
            kept_m += (fwd_off[u + 1] - fwd_off[u]) as usize;
        }
    }
    let kept_bytes = kept_m
        .checked_mul(size_of::<(u32, Role, u32)>())
        .ok_or(Halt::Memory(usize::MAX))?;
    post.check(it, kept_bytes)?;
    temp_held = temp_held.saturating_add(kept_bytes);
    sync(post, temp_held);

    let mut kept_cont: Vec<(u32, Role, u32)> = Vec::with_capacity(kept_m);
    for u in 0..n {
        tick_n(1)?;
        if !forward_reachable[u] {
            continue;
        }
        let start = fwd_off[u] as usize;
        let end = fwd_off[u + 1] as usize;
        for &(l, v) in &fwd_edges[start..end] {
            tick_n(1)?;
            kept_cont.push((u as u32, l, v));
        }
    }
    drop((fwd_off, fwd_edges));
    temp_held = temp_held.saturating_sub(fwd_csr_bytes);
    sync(post, temp_held);

    super::dl_rules::sort_polled(&mut kept_cont, &mut tick_n)?;
    kept_cont.dedup();
    tick_n(kept_cont.len())?;

    let mut start_entered = false;
    for &(_, _, v) in &kept_cont {
        tick_n(1)?;
        if v == a_start {
            start_entered = true;
            break;
        }
    }
    let state_ex_bytes = n
        .checked_mul(size_of::<Ex>())
        .ok_or(Halt::Memory(usize::MAX))?;
    post.check(it, state_ex_bytes)?;
    temp_held = temp_held.saturating_add(state_ex_bytes);
    sync(post, temp_held);
    let mut state_ex = vec![TOP; n];

    let scope_grow = it
        .begin_scope_growth(Scope::RangeAuto(r))
        .ok_or(Halt::Memory(usize::MAX))?;
    post.check(it, scope_grow)?;
    it.begin_scope(Scope::RangeAuto(r));
    let fresh_res: Result<(), Halt> = (|| {
        for (s, slot) in state_ex.iter_mut().enumerate() {
            tick_n(1)?;
            if forward_reachable[s] && (s as u32 != a_start || start_entered) {
                let fresh_grow = it.fresh_class_growth().ok_or(Halt::Memory(usize::MAX))?;
                post.check(it, fresh_grow)?;
                *slot = it.fresh_class();
            }
        }
        Ok(())
    })();
    it.end_scope();
    fresh_res?;

    if forward_reachable[a_start as usize] && start_entered {
        push_sub(ax, post, it, (TOP, state_ex[a_start as usize]))?;
    }
    for &(u, l, v) in &kept_cont {
        tick_n(1)?;
        let target = state_ex[v as usize];
        let univ_grow = it
            .made_universal_growth(l, target)
            .ok_or(Halt::Memory(usize::MAX))?;
        post.check(it, univ_grow)?;
        let fa = it.made_universal(l, target);
        let src = state_ex[u as usize];
        if src != fa {
            push_sub(ax, post, it, (src, fa))?;
        }
    }
    drop(kept_cont);
    temp_held = temp_held.saturating_sub(kept_bytes);
    sync(post, temp_held);

    for &(u, l, c) in &outputs {
        tick_n(1)?;
        if !forward_reachable[u as usize] {
            continue;
        }
        let univ_grow = it
            .made_universal_growth(l, c)
            .ok_or(Halt::Memory(usize::MAX))?;
        post.check(it, univ_grow)?;
        let fa = it.made_universal(l, c);
        let src = state_ex[u as usize];
        if src != fa {
            push_sub(ax, post, it, (src, fa))?;
        }
    }
    Ok(())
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
        let clash_same = &ax.horn.as_ref().unwrap().clash;
        assert_eq!(clash_same.len(), 1);
        assert_eq!(clash_same[0].len(), 1);
        assert!(clash_same[0][0].1, "repeated property sets repeated flag");

        let mut obj_mix_vec = vec![p; 500];
        obj_mix_vec.push(q);
        let obj_mix = AxiomKind::DisjointObjectProperties(obj_mix_vec.into());
        let mut it = Interner::new();
        let mut ax = Axioms::default();
        let taken = normalize(&[&obj_mix], &mut it, &mut ax, None, &|| false).unwrap();
        assert_eq!(taken, vec![true]);
        // One factored group containing [(p, true), (q, false)].
        let clash_mix = &ax.horn.as_ref().unwrap().clash;
        assert_eq!(clash_mix.len(), 1);
        assert_eq!(clash_mix[0].len(), 2);
        assert_eq!(clash_mix[0].iter().filter(|&&(_, rep)| rep).count(), 1);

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
        // produce a single linear group of 400 entries (~3.2 KiB), while interning
        // those 400 properties + inverses adds > 38 KiB to the interner. A limit just
        // above pre-interning baseline + group bytes must reject rather than admit an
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
        let group_bytes = 400usize * std::mem::size_of::<(Role, bool)>();
        let tight_limit = pre_baseline + group_bytes + 1024;
        let err = normalize(
            &[&disjoint_400],
            &mut it,
            &mut ax,
            Some(tight_limit),
            &|| false,
        );
        assert!(
            matches!(err, Err(Halt::Memory(_))),
            "expected Halt::Memory when post-interning + group exceed limit, got {err:?}"
        );

        // Verify a limit above post-interning + group bytes succeeds cleanly without O(n^2) pairs.
        let mut it_ok = Interner::new();
        let mut ax_ok = Axioms::default();
        let taken = normalize(
            &[&disjoint_400],
            &mut it_ok,
            &mut ax_ok,
            Some(pre_baseline + group_bytes + 512 * 1024),
            &|| false,
        )
        .unwrap();
        assert_eq!(taken, vec![true]);
        let groups = &ax_ok.horn.as_ref().unwrap().clash;
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].len(), 400);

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
        // 1. Multiple DisjointObjectProperties axioms committing into `h.clash` store
        // linear groups (2 groups total: 400 entries + 1 repeated entry) rather than 400*399 pairs.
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
        let group_bytes = 400usize * std::mem::size_of::<(Role, bool)>();

        let mut it = Interner::new();
        let mut ax = Axioms::default();
        let pre_baseline = it.bytes() + ax.bytes();
        // Tight limit below interning + group storage must reject cleanly without modifying `ax`.
        let tight_limit = pre_baseline + group_bytes;
        let err = normalize(
            &[&disjoint_400, &dup_first],
            &mut it,
            &mut ax,
            Some(tight_limit),
            &|| false,
        );
        assert!(
            matches!(err, Err(Halt::Memory(_))),
            "expected Halt::Memory when Horn clash normalization exceeds budget, got {err:?}"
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
            Some(pre_baseline + 512 * 1024),
            &|| false,
        )
        .unwrap();
        assert_eq!(taken, vec![true, true]);
        let groups = &ax_ok.horn.as_ref().unwrap().clash;
        assert_eq!(groups.len(), 2);
        assert_eq!(groups[0].len(), 400);
        assert_eq!(groups[1].len(), 1);
        assert!(groups[1][0].1);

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

    /// Independent ground-truth grammar fixpoint computing every role word `w`
    /// (`1 <= |w| <= max_len`) derivable under `(role_subs, chains)` closed under inverses,
    /// without invoking `RoleBox`'s automaton builder.
    fn ref_derivable_words(
        it: &Interner,
        role_subs: &[(Role, Role)],
        chains: &[(Vec<Role>, Role)],
        max_len: usize,
    ) -> Vec<BTreeSet<Vec<Role>>> {
        let n = it.roles.len();
        let inv = inverses(it);
        let mut all_subs = role_subs.to_vec();
        for &(r, s) in role_subs {
            let (ir, is) = (inv[r as usize], inv[s as usize]);
            if ir != NO_ROLE && is != NO_ROLE {
                all_subs.push((ir, is));
            }
        }
        let mut all_chains = chains.to_vec();
        for (ops, t) in chains {
            let it_r = inv[*t as usize];
            if it_r != NO_ROLE && ops.iter().all(|&o| inv[o as usize] != NO_ROLE) {
                let rev: Vec<Role> = ops.iter().rev().map(|&o| inv[o as usize]).collect();
                all_chains.push((rev, it_r));
            }
        }
        let mut lang: Vec<BTreeSet<Vec<Role>>> =
            (0..n as Role).map(|r| BTreeSet::from([vec![r]])).collect();
        loop {
            let mut changed = false;
            for &(s, t) in &all_subs {
                let src: Vec<Vec<Role>> = lang[s as usize].iter().cloned().collect();
                for w in src {
                    changed |= lang[t as usize].insert(w);
                }
            }
            for (ops, t) in &all_chains {
                let mut acc: Vec<Vec<Role>> = vec![Vec::new()];
                for &op in ops {
                    let mut next = Vec::new();
                    for prefix in &acc {
                        for w in &lang[op as usize] {
                            if prefix.len() + w.len() <= max_len {
                                let mut combined = prefix.clone();
                                combined.extend_from_slice(w);
                                next.push(combined);
                            }
                        }
                    }
                    acc = next;
                    if acc.is_empty() {
                        break;
                    }
                }
                for w in acc {
                    if !w.is_empty() && w.len() <= max_len {
                        changed |= lang[*t as usize].insert(w);
                    }
                }
            }
            if !changed {
                break;
            }
        }
        lang
    }

    /// Independent subrole-closed language expansion of an [`EpsFree`] automaton up to
    /// `max_len`, mapping each accepted role-label word `l_1 ... l_k` to all subrole words
    /// `s_1 ... s_k` with `s_i ⊑* l_i`.
    fn expand_nfa_under_sub(
        nfa: &Nfa,
        rb: &RoleBox,
        roles_count: Role,
        max_len: usize,
    ) -> BTreeSet<Vec<Role>> {
        let raw = words(&nfa.eps_free(), roles_count, max_len);
        let subs_of: Vec<Vec<Role>> = (0..roles_count)
            .map(|r| (0..roles_count).filter(|&s| rb.sub(s, r)).collect())
            .collect();
        let mut out = BTreeSet::new();
        for w in raw {
            if w.is_empty() {
                continue;
            }
            let mut acc: Vec<Vec<Role>> = vec![Vec::new()];
            for &l in &w {
                let mut next = Vec::new();
                for prefix in &acc {
                    for &s in &subs_of[l as usize] {
                        let mut v = prefix.clone();
                        v.push(s);
                        next.push(v);
                    }
                }
                acc = next;
            }
            out.extend(acc);
        }
        out
    }

    /// Differential tests comparing on-demand `RoleBox::ensure_auto` + `is_regular`
    /// against an independent grammar-fixpoint language reference across inverses,
    /// recursive chains, shared subautomata, and genuinely irregular hierarchies.
    #[test]
    fn on_demand_role_automata_match_eager_and_reject_irregular() {
        let mut it = Interner::new();
        let names = [
            "a", "b", "c", "sub", "left", "right", "tr", "caller1", "caller2",
        ];
        let mut obj = Vec::new();
        let mut inv = Vec::new();
        for name in names {
            let p = ObjectProperty::new(format!("http://ex.org/{name}"));
            obj.push(it.role(RoleName::Object(p.clone())));
            inv.push(it.role(RoleName::Inverse(p)));
        }
        let [a, b, c, sub, left, right, tr, caller1, caller2] = obj.try_into().unwrap();
        let [
            a_i,
            b_i,
            c_i,
            sub_i,
            left_i,
            right_i,
            tr_i,
            caller1_i,
            caller2_i,
        ] = inv.try_into().unwrap();

        let role_subs = vec![(a, sub), (a_i, sub_i), (sub, caller1), (sub_i, caller1_i)];
        // Includes:
        // - simple chain a ∘ b ⊑ sub (shared subautomaton)
        // - two callers of `sub`: sub ∘ c ⊑ caller1 and b ∘ sub ⊑ caller2
        // - left-recursive: left ∘ a ⊑ left
        // - right-recursive: b ∘ right ⊑ right
        // - transitive: tr ∘ tr ⊑ tr, plus sub ∘ tr ⊑ caller2
        let chains = vec![
            (vec![a, b], sub),
            (vec![sub, c], caller1),
            (vec![b, sub], caller2),
            (vec![left, a], left),
            (vec![b, right], right),
            (vec![tr, tr], tr),
            (vec![sub, tr], caller2),
        ];

        let max_len = 4;
        let ref_lang = ref_derivable_words(&it, &role_subs, &chains, max_len);
        let mut on_demand = RoleBox::new(&it, &role_subs, &chains, None, &|| false).unwrap();
        assert!(on_demand.is_regular(None, &|| false).unwrap());
        assert!(
            on_demand.autos.is_empty(),
            "no automata built before demand"
        );

        // Build only a subset on demand (including inverses and both callers of `sub`)
        // and verify each automaton's subrole-closed language matches the independent
        // grammar fixpoint word-for-word up to length 4.
        let queried = [
            caller1, caller1_i, caller2, caller2_i, left, left_i, right, right_i, tr, tr_i,
        ];
        let roles_count = it.roles.len() as Role;
        for &r in &queried {
            assert!(on_demand.ensure_auto(r, None, &|| false).unwrap());
            let got = expand_nfa_under_sub(&on_demand.autos[&r], &on_demand, roles_count, max_len);
            assert_eq!(
                got, ref_lang[r as usize],
                "accepted path language mismatch against independent grammar for role {r}"
            );
        }
        // `sub` and `sub_i` were cached once and reused by both callers.
        assert!(on_demand.autos.contains_key(&sub));
        assert!(on_demand.autos.contains_key(&sub_i));
        assert_eq!(
            expand_nfa_under_sub(&on_demand.autos[&sub], &on_demand, roles_count, max_len),
            ref_lang[sub as usize]
        );
        assert_eq!(
            expand_nfa_under_sub(&on_demand.autos[&sub_i], &on_demand, roles_count, max_len),
            ref_lang[sub_i as usize]
        );
        // Simple roles (`a`, `b`, `c`) were never materialized as automata.
        assert!(!on_demand.autos.contains_key(&a));
        assert!(!on_demand.autos.contains_key(&b));
        assert!(!on_demand.autos.contains_key(&c));
        assert!(!on_demand.autos.contains_key(&a_i));
        assert!(!on_demand.autos.contains_key(&b_i));
        assert!(!on_demand.autos.contains_key(&c_i));

        // Genuinely irregular hierarchies MUST still be rejected by both `is_regular` and `ensure_auto`.
        type IrregularCase<'a> = (&'a str, Vec<(Role, Role)>, Vec<(Vec<Role>, Role)>);
        let irregular_cases: Vec<IrregularCase<'_>> = vec![
            (
                "sandwich r ∘ a ∘ r ⊑ r",
                vec![],
                vec![(vec![left, a, left], left)],
            ),
            (
                "double-prefix r ∘ r ∘ a ⊑ r",
                vec![],
                vec![(vec![left, left, a], left)],
            ),
            (
                "mutual recursion p ∘ a ⊑ q and q ∘ b ⊑ p",
                vec![],
                vec![(vec![caller1, a], caller2), (vec![caller2, b], caller1)],
            ),
            (
                "subrole cycle r ∘ a ⊑ t with t ⊑ r",
                vec![(sub, left), (sub_i, left_i)],
                vec![(vec![left, a], sub)],
            ),
        ];
        for (label, subs, ch) in irregular_cases {
            let mut rb = RoleBox::new(&it, &subs, &ch, None, &|| false).unwrap();
            assert!(
                !rb.is_regular(None, &|| false).unwrap(),
                "is_regular must reject irregular case: {label}"
            );
            let mut any_rejected = false;
            for r in 0..rb.simple.len() as Role {
                if !rb.simple(r) && !rb.ensure_auto(r, None, &|| false).unwrap() {
                    any_rejected = true;
                    break;
                }
            }
            assert!(
                any_rejected,
                "ensure_auto must also reject irregular case: {label}"
            );
        }

        // Cooperative polling and memory limits halt `is_regular` and `ensure_auto`.
        let rb_poll = RoleBox::new(&it, &role_subs, &chains, None, &|| false).unwrap();
        assert!(matches!(
            rb_poll.is_regular(Some(1), &|| false),
            Err(Halt::Memory(_))
        ));
        let mut rb_mem = RoleBox::new(&it, &role_subs, &chains, None, &|| false).unwrap();
        assert!(matches!(
            rb_mem.ensure_auto(caller2, Some(1), &|| false),
            Err(Halt::Memory(_))
        ));
    }

    /// Deep regular ladder `p_i ∘ s ⊑ p_{i+1}` (2,500 levels) run on a 2 MiB worker thread
    /// stack must neither overflow the stack nor bypass `MAX_STATES` / memory caps.
    #[test]
    fn on_demand_deep_ladder_iterative_no_stack_overflow() {
        let handle = std::thread::Builder::new()
            .name("horn-deep-ladder".into())
            .stack_size(2 * 1024 * 1024)
            .spawn(|| {
                let depth = 2_500usize;
                let mut it = Interner::new();
                let s_prop = ObjectProperty::new("http://ex.org/step");
                let s = it.role(RoleName::Object(s_prop.clone()));
                it.role(RoleName::Inverse(s_prop));
                let mut ps = Vec::with_capacity(depth + 1);
                for i in 0..=depth {
                    let p = ObjectProperty::new(format!("http://ex.org/lad_{i}"));
                    ps.push(it.role(RoleName::Object(p.clone())));
                    it.role(RoleName::Inverse(p));
                }
                let mut chains = Vec::with_capacity(depth);
                for i in 0..depth {
                    chains.push((vec![ps[i], s], ps[i + 1]));
                }
                let mut rb = RoleBox::new(&it, &[], &chains, None, &|| false).unwrap();
                assert!(
                    rb.is_regular(None, &|| false).unwrap(),
                    "deep acyclic ladder is regular"
                );
                // Total states across 2,500 levels exceed MAX_STATES -> clean Ok(false), no stack overflow.
                assert!(
                    !rb.ensure_auto(ps[depth], None, &|| false).unwrap(),
                    "2,500-level ladder must cleanly hit MAX_STATES without stack overflow"
                );
                // Under a tight memory budget, the workstack itself is admitted before growth and halts cleanly.
                let mut rb_tight = RoleBox::new(&it, &[], &chains, None, &|| false).unwrap();
                let tight = rb_tight.retained_bytes() + 4096;
                assert!(
                    matches!(
                        rb_tight.ensure_auto(ps[depth], Some(tight), &|| false),
                        Err(Halt::Memory(_))
                    ),
                    "tight budget must halt workstack growth cleanly"
                );
            })
            .expect("spawn 2 MiB worker thread");
        handle
            .join()
            .expect("worker thread must not overflow stack");
    }

    /// Tight memory budget and shared `Limits::charge` callback are enforced across
    /// `RoleBox`, on-demand NFA construction, and `final_labels` scratch in `horn::normalize`.
    #[test]
    fn horn_normalize_on_demand_nfa_and_final_labels_share_admission_budget() {
        use crate::classify::Limits;
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};

        // Regular doubling hierarchy p_0 .. p_11 (2^11 = 2048 states, ~60 KiB transitions)
        // inspected by both a positive universal and a range constraint (exercising
        // `ensure_auto_admit` and `final_labels_admit`).
        let mut axioms: Vec<AxiomKind> = Vec::new();
        let mut props = Vec::new();
        for i in 0..=11 {
            let p = ObjectProperty::new(format!("http://ex.org/mem_{i}"));
            axioms.push(AxiomKind::Declaration(Entity::ObjectProperty(p.clone())));
            props.push(p);
        }
        for i in 0..11 {
            axioms.push(AxiomKind::SubObjectPropertyOf(
                SubObjectPropertyExpression::Chain(vec![
                    ObjectPropertyExpression::Property(props[i].clone()),
                    ObjectPropertyExpression::Property(props[i].clone()),
                ]),
                ObjectPropertyExpression::Property(props[i + 1].clone()),
            ));
        }
        let a = Class::new("http://ex.org/A");
        let b = Class::new("http://ex.org/B");
        let c = Class::new("http://ex.org/C");
        axioms.push(AxiomKind::SubClassOf(
            ClassExpression::Class(a),
            ClassExpression::ObjectAllValuesFrom(
                ObjectPropertyExpression::Property(props[11].clone()),
                Box::new(ClassExpression::Class(b)),
            ),
        ));
        axioms.push(AxiomKind::ObjectPropertyRange(
            ObjectPropertyExpression::Property(props[11].clone()),
            ClassExpression::Class(c),
        ));
        let refs: Vec<&AxiomKind> = axioms.iter().collect();

        // Measure unconstrained peak through the shared pool charge callback.
        let peak_unbounded = Arc::new(AtomicUsize::new(0));
        let p_cb = peak_unbounded.clone();
        let limits_unbounded = Limits {
            charge: Some(Arc::new(move |n| {
                p_cb.fetch_add(n, Ordering::Relaxed);
                true
            })),
            ..Limits::default()
        };
        let mut it = Interner::new();
        let mut ax = Axioms::default();
        let b_unbounded = super::super::numeric::Budget::new(&limits_unbounded, 0, None);
        it.ranges.begin(b_unbounded.clone());
        b_unbounded.refresh_base(it.bytes()).unwrap();
        b_unbounded.begin_pairs(ax.bytes());
        let taken = normalize(&refs, &mut it, &mut ax, None, &|| false).unwrap();
        b_unbounded.end_pairs();
        it.ranges.end();
        assert!(taken.iter().any(|&t| t));
        let total_charged = peak_unbounded.load(Ordering::Relaxed);
        assert!(
            total_charged > 64 * 1024,
            "shared charge callback must observe on-demand NFA and final_labels bytes, got {total_charged}"
        );

        // Enforce a tight cap via the shared `Limits::charge` callback (strictly below
        // the peak observed above, with `limit: None` so only the shared pool enforces it).
        let tight_cap = total_charged / 2;
        let granted = Arc::new(AtomicUsize::new(0));
        let g_cb = granted.clone();
        let limits_tight = Limits {
            charge: Some(Arc::new(move |n| {
                let was = g_cb.load(Ordering::Relaxed);
                if was.saturating_add(n) > tight_cap {
                    return false;
                }
                g_cb.store(was + n, Ordering::Relaxed);
                true
            })),
            ..Limits::default()
        };
        let mut it2 = Interner::new();
        let mut ax2 = Axioms::default();
        let b_tight = super::super::numeric::Budget::new(&limits_tight, 0, None);
        it2.ranges.begin(b_tight.clone());
        b_tight.refresh_base(it2.bytes()).unwrap();
        b_tight.begin_pairs(ax2.bytes());
        let res = normalize(&refs, &mut it2, &mut ax2, None, &|| false);
        b_tight.end_pairs();
        it2.ranges.end();
        assert!(
            matches!(res, Err(Halt::Memory(_))),
            "shared charge callback cap must halt on-demand NFA / final_labels growth, got {res:?}"
        );
    }

    /// On-demand automata in `horn::normalize` recover the Horn tier even when an
    /// uninspected deep regular role hierarchy would exceed `MAX_STATES` if built eagerly.
    #[test]
    fn horn_normalize_skips_uninspected_huge_automata() {
        let mut axioms: Vec<AxiomKind> = Vec::new();
        // Build a regular doubling hierarchy p_0, p_1, ..., p_17 where p_{k} ∘ p_{k} ⊑ p_{k+1}
        // (strictly regular, acyclic, 2^17 > MAX_STATES if eagerly built), never inspected by
        // any universal, negative existential, or range constraint.
        let mut props = Vec::new();
        for i in 0..=17 {
            let p = ObjectProperty::new(format!("http://ex.org/big_{i}"));
            axioms.push(AxiomKind::Declaration(Entity::ObjectProperty(p.clone())));
            props.push(p);
        }
        for i in 0..17 {
            axioms.push(AxiomKind::SubObjectPropertyOf(
                SubObjectPropertyExpression::Chain(vec![
                    ObjectPropertyExpression::Property(props[i].clone()),
                    ObjectPropertyExpression::Property(props[i].clone()),
                ]),
                ObjectPropertyExpression::Property(props[i + 1].clone()),
            ));
        }
        // Add a simple Horn universal axiom on an unrelated small transitive role `small`.
        let small = ObjectProperty::new("http://ex.org/small");
        let a = Class::new("http://ex.org/A");
        let b = Class::new("http://ex.org/B");
        axioms.push(AxiomKind::TransitiveObjectProperty(
            ObjectPropertyExpression::Property(small.clone()),
        ));
        axioms.push(AxiomKind::SubClassOf(
            ClassExpression::Class(a),
            ClassExpression::ObjectAllValuesFrom(
                ObjectPropertyExpression::Property(small),
                Box::new(ClassExpression::Class(b)),
            ),
        ));

        let mut it = Interner::new();
        let mut ax = Axioms::default();
        let refs: Vec<&AxiomKind> = axioms.iter().collect();
        let taken = normalize(&refs, &mut it, &mut ax, None, &|| false).unwrap();
        assert!(
            taken.iter().any(|&t| t),
            "on-demand Horn normalization must admit the Horn axioms when huge roles are uninspected"
        );
        let horn_ax = ax.horn.expect("horn axioms committed");
        assert!(
            horn_ax.autos.len() <= 2,
            "only the inspected `small` role automaton should be built, got {}",
            horn_ax.autos.len()
        );
    }

    #[test]
    fn horn_admit_vec_and_eps_free_admit_reallocation_overlap_peak() {
        use std::mem::size_of;

        // 1. `admit_vec_push` admits `old_cap + new_cap` overlap peak and settles to `new_cap`.
        let mut v: Vec<u64> = Vec::new();
        let mut scratch = 0usize;
        let mut peaks = Vec::new();
        for i in 0..9u64 {
            admit_vec_push(&mut v, i, &mut scratch, &mut |peak| {
                peaks.push(peak);
                Ok(())
            })
            .unwrap();
        }
        assert_eq!(
            peaks,
            vec![
                4 * size_of::<u64>(),
                (4 + 8) * size_of::<u64>(),
                (8 + 16) * size_of::<u64>(),
            ]
        );
        assert_eq!(scratch, 16 * size_of::<u64>());

        // Refusing between `new_cap` and `old_cap + new_cap` leaves `v` and `scratch` untouched.
        let mut v2: Vec<u64> = Vec::new();
        let mut scratch2 = 0usize;
        for i in 0..4u64 {
            admit_vec_push(&mut v2, i, &mut scratch2, &mut |_| Ok(())).unwrap();
        }
        let between_cap = 10 * size_of::<u64>(); // > 8 * 8 (new_cap), < (4 + 8) * 8 (overlap)
        let err = admit_vec_push(&mut v2, 4, &mut scratch2, &mut |peak| {
            if peak > between_cap {
                Err(Halt::Memory(peak))
            } else {
                Ok(())
            }
        });
        assert_eq!(err, Err(Halt::Memory((4 + 8) * size_of::<u64>())));
        assert_eq!(v2.len(), 4);
        assert_eq!(v2.capacity(), 4);
        assert_eq!(scratch2, 4 * size_of::<u64>());

        // 2. `admit_vec_reserve` admits `old_cap + new_cap` overlap peak and settles to `new_cap`.
        let mut reserve_peaks = Vec::new();
        admit_vec_reserve(&mut v2, 6, &mut scratch2, &mut |peak| {
            reserve_peaks.push(peak);
            Ok(())
        })
        .unwrap();
        assert_eq!(reserve_peaks, vec![(4 + 10) * size_of::<u64>()]);
        assert_eq!(scratch2, 10 * size_of::<u64>());

        // 3. `eps_free_admit` admits `base_bytes + old_cap + new_cap` on `trans` reallocation.
        let nfa = Nfa {
            states: 2,
            start: 0,
            end: 1,
            trans: (0..9 as Role).map(|l| (0, Some(l), 1)).collect(),
        };
        let n = 2usize;
        let lbl_m = 9usize;
        let expected_base = (n + 1) * 2 * size_of::<u32>()
            + n * (6 * size_of::<u32>() + size_of::<Option<u32>>() + 3)
            + lbl_m * size_of::<(Role, u32)>();
        let mut max_admitted = 0usize;
        let ef = nfa
            .eps_free_admit(
                &mut |extra| {
                    max_admitted = max_admitted.max(extra);
                    Ok(())
                },
                &|| false,
            )
            .unwrap();
        assert_eq!(ef.trans.len(), 9);
        let expected_overlap = expected_base + (8 + 16) * size_of::<(u32, Role, u32)>();
        assert_eq!(max_admitted, expected_overlap);

        // A cap between `base + new_cap` and `base + old_cap + new_cap` must refuse cleanly.
        let below_overlap = expected_overlap - 1;
        let refused = nfa.eps_free_admit(
            &mut |extra| {
                if extra > below_overlap {
                    Err(Halt::Memory(extra))
                } else {
                    Ok(())
                }
            },
            &|| false,
        );
        assert_eq!(refused, Err(Halt::Memory(expected_overlap)));
    }

    #[test]
    fn a_wide_epsilon_closure_polls_and_respects_the_remaining_grant() {
        // Each branch can start the next one. The labelled transition
        // table of the epsilon-free automaton grows quadratically.
        let states = 2_000;
        let nfa = Nfa {
            states,
            start: 0,
            end: states - 1,
            trans: (0..states - 1)
                .flat_map(|i| [(i, None, i + 1), (i, Some(i), i + 1)])
                .collect(),
        };
        let room = 512 << 10;
        let (result, sample) = super::super::numeric::tests::measure(|| {
            nfa.eps_free_admit(
                &mut |bytes| {
                    if bytes > room {
                        Err(Halt::Memory(bytes))
                    } else {
                        Ok(())
                    }
                },
                &|| false,
            )
        });
        assert!(matches!(result, Err(Halt::Memory(n)) if n > room));
        assert!(sample.peak <= room);
        let polls = std::cell::Cell::new(0);
        assert_eq!(
            nfa.eps_free_admit(&mut |_| Ok(()), &|| {
                polls.set(polls.get() + 1);
                polls.get() >= 10
            }),
            Err(Halt::Stopped)
        );
    }

    #[test]
    fn horn_emit_uncovered_range_auto_accounts_full_label_uncovered_table() {
        use std::mem::size_of;

        // Build a minimal RoleBox with one non-simple role `r` whose automaton has 16
        // distinct uncovered final labels `l0..l15` (so `label_uncovered` grows through
        // 4 -> 8 -> 16 -> 32 buckets, and `outputs` grows through 4 -> 8 -> 16).
        let n_labels = 16usize;
        let mut it = Interner::new();
        let r = it.role(RoleName::Object(ObjectProperty::new("http://ex.org/lu#r")));
        let mut labels = Vec::with_capacity(n_labels);
        for i in 0..n_labels {
            labels.push(it.role(RoleName::Object(ObjectProperty::new(format!(
                "http://ex.org/lu#l{i}"
            )))));
        }
        let filler = it.class(&Class::new("http://ex.org/lu#C"));
        let n_roles = it.roles.len();
        let mut rb = RoleBox {
            sup: (0..n_roles as Role).map(|x| vec![x]).collect(),
            chains: Vec::new(),
            simple: vec![true; n_roles],
            autos: FxHashMap::default(),
            states: 2,
            bytes: 0,
            auto_bytes: 0,
            auto_trans_bytes: 0,
        };
        rb.simple[r as usize] = false;
        let nfa = Nfa {
            states: 2,
            start: 0,
            end: 1,
            trans: labels.iter().map(|&l| (0, Some(l), 1)).collect(),
        };
        rb.autos.insert(r, nfa);
        let a_retained = rb.autos[&r]
            .eps_free_admit(&mut |_| Ok(()), &|| false)
            .unwrap()
            .retained_bytes();

        let by_filler: FxHashMap<Ex, Vec<Role>> = FxHashMap::default();
        let mut ax = Axioms::default();
        let mut keep_auto = vec![false; n_roles];
        let base_fixed = rb.retained_bytes();
        let budget_pool = super::super::numeric::Budget::new(
            &crate::classify::Limits {
                max_memory: Some(64 * 1024 * 1024),
                ..Default::default()
            },
            0,
            None,
        );
        let base_bytes = it.bytes() + ax.bytes();
        let _ = budget_pool.baseline(base_bytes);
        budget_pool.begin_pairs(base_bytes);
        it.ranges.begin(budget_pool.clone());
        let mut post = DetachedBudget {
            limit: Some(64 * 1024 * 1024),
            initial_ax_bytes: ax.bytes(),
            dt_static_bytes: None,
            fixed_bytes: base_fixed,
            accum_bytes: 0,
            pool: Some(budget_pool.clone()),
        };
        post.set_fixed(base_fixed);
        let push_sub = |ax: &mut Axioms,
                        post: &mut DetachedBudget,
                        it: &Interner,
                        pair: (Ex, Ex)|
         -> Result<(), Halt> {
            let old_cap = ax.subs.capacity();
            if ax.subs.len() == old_cap {
                let next_cap = old_cap.saturating_mul(2).max(4);
                let grow = next_cap.saturating_mul(size_of::<(Ex, Ex)>());
                post.check(it, grow)?;
            }
            ax.subs.push(pair);
            let delta = ax
                .subs
                .capacity()
                .saturating_sub(old_cap)
                .saturating_mul(size_of::<(Ex, Ex)>());
            if delta > 0 {
                post.add_accum(delta);
            }
            Ok(())
        };
        emit_uncovered_range_auto(
            r,
            &[filler],
            &rb,
            &by_filler,
            &[],
            1,
            &mut keep_auto,
            &mut ax,
            &mut it,
            &mut post,
            base_fixed,
            &push_sub,
            &|| false,
        )
        .unwrap();
        post.set_fixed(base_fixed);
        budget_pool.end_pairs();
        it.ranges.end();

        // When the 15th distinct label triggers the `16 -> 32` bucket rehash of
        // `label_uncovered` (cap 14 -> 28), live `temp_held` already holds:
        // - `a_retained`
        // - `hash_table_bytes(14, size_of::<(Role, Vec<Ex>)>())` (16 full buckets + ctrl + trailer)
        // - `14 * 4 * size_of::<Ex>()` (`needed` vecs)
        // - `16 * size_of::<(u32, Role, Ex)>()` (`outputs` cap 16)
        // plus `next_hash_table_bytes(14, size_of::<(Role, Vec<Ex>)>())` (32 full buckets) and
        // `4 * size_of::<Ex>()` for the 15th `needed` vec.
        let entry_sz = size_of::<(Role, Vec<Ex>)>();
        let full_14_table = super::super::dl_clause::hash_table_bytes(14, entry_sz);
        let usable_only_14 = 14 * (entry_sz + 1);
        assert!(
            full_14_table > usable_only_14,
            "full hash-table allocation must exceed usable-slots estimate"
        );
        let next_32_table = super::super::dl_clause::next_hash_table_bytes(14, entry_sz).unwrap();
        let expected_rehash_peak = base_bytes
            + base_fixed
            + a_retained
            + full_14_table
            + next_32_table
            + 15 * 4 * size_of::<Ex>()
            + 16 * size_of::<(u32, Role, Ex)>();
        assert!(
            budget_pool.peak() >= expected_rehash_peak,
            "peak {} must include full hash-table baseline ({full_14_table} vs usable {usable_only_14}), expected >= {expected_rehash_peak}",
            budget_pool.peak()
        );
    }

    #[test]
    fn horn_normalize_skips_matched_one_of_before_scope_axiom_clone() {
        use crate::model::{Individual, NamedIndividual};

        let c = Class::new("http://ex.org/oneof#C");
        let members: std::collections::BTreeSet<Individual> = (0..1_000)
            .map(|i| Individual::Named(NamedIndividual::new(format!("http://ex.org/oneof#a{i}"))))
            .collect();
        let split_ax = AxiomKind::EquivalentClasses(
            [
                ClassExpression::Class(c),
                ClassExpression::ObjectOneOf(members),
            ]
            .into(),
        );

        let mut it = Interner::new();
        let mut ax = Axioms::default();
        let scope_before = it.scope_bytes();
        let taken = normalize(&[&split_ax], &mut it, &mut ax, None, &|| false).unwrap();
        assert_eq!(taken, vec![false]);
        assert_eq!(
            it.scope_bytes(),
            scope_before,
            "matched named ObjectOneOf split must be rejected before scope_axiom clones it"
        );

        // Cancellation during the pre-scope split scan also halts without cloning the axiom.
        let polls = std::cell::Cell::new(0usize);
        let err = normalize(&[&split_ax], &mut it, &mut ax, None, &|| {
            let n = polls.get() + 1;
            polls.set(n);
            n >= 4
        });
        assert_eq!(err, Err(Halt::Stopped));
        assert!(polls.get() >= 4);
        assert_eq!(
            it.scope_bytes(),
            scope_before,
            "cancelled split scan must leave scope_bytes unchanged"
        );
    }
}

#[cfg(test)]
mod taxon_tests {
    use super::*;
    use crate::classify::{Limits, Saturation, certified};
    use std::cell::Cell;
    use std::sync::{Arc, atomic::AtomicUsize};

    fn parsed(body: &str) -> Vec<Axiom> {
        crate::ofn_read::parse(&format!("Prefix(:=<urn:t:>) Ontology({body})"))
            .unwrap()
            .axioms
    }

    #[test]
    fn taxon_pair_is_exact_and_polled() {
        use ClassExpression as C;
        let p = ObjectPropertyExpression::Property(ObjectProperty::new("urn:t:p"));
        let inverse = ObjectPropertyExpression::InverseOf(p.named().clone());
        let a = C::Class(Class::new("urn:t:A"));
        let b = C::Class(Class::new("urn:t:B"));
        let some = |r: &ObjectPropertyExpression, f: &C| {
            C::ObjectSomeValuesFrom(r.clone(), Box::new(f.clone()))
        };
        let neg = |r: &ObjectPropertyExpression, f: &C| {
            some(r, &C::ObjectComplementOf(Box::new(f.clone())))
        };
        let normalize_one = |ax: &AxiomKind, cap, cancel| {
            normalize(
                &[ax],
                &mut Interner::new(),
                &mut Axioms::default(),
                cap,
                &|| cancel,
            )
        };
        for r in [&p, &inverse] {
            for f in [
                &a,
                &C::ObjectIntersectionOf([a.clone(), b.clone()].into_iter().collect()),
            ] {
                let yes = some(r, f);
                let no = neg(r, f);
                for operands in [vec![yes.clone(), no.clone()], vec![no.clone(), yes.clone()]] {
                    let cs = Multiset::from_sorted_vec(operands);
                    assert_eq!(taxon_pair(&cs, &|| false).unwrap(), Some(&yes));
                    let ax = AxiomKind::DisjointClasses(cs);
                    assert_eq!(normalize_one(&ax, None, false).unwrap(), [true]);
                    assert!(matches!(
                        normalize_one(&ax, Some(0), false),
                        Err(Halt::Memory(_))
                    ));
                    assert_eq!(normalize_one(&ax, None, true), Err(Halt::Stopped));
                }
            }
        }
        let yes = some(&p, &a);
        for operands in [
            vec![yes.clone(), neg(&inverse, &a)],
            vec![yes.clone(), neg(&p, &b)],
            vec![yes.clone(), yes.clone()],
            vec![yes.clone(), neg(&p, &a), b.clone()],
        ] {
            assert!(taxon_pair(&operands.into(), &|| false).unwrap().is_none());
        }
        let unsupported = C::ObjectUnionOf([a, b].into_iter().collect());
        let ax =
            AxiomKind::DisjointClasses(vec![some(&p, &unsupported), neg(&p, &unsupported)].into());
        assert_eq!(normalize_one(&ax, None, false).unwrap(), [false]);
    }

    #[test]
    fn taxon_match_polls_wide_fillers_and_admits_both_copies() {
        use ClassExpression as C;
        let p = ObjectPropertyExpression::Property(ObjectProperty::new("urn:t:p"));
        let a = C::ObjectIntersectionOf(
            (0..100)
                .map(|i| C::Class(Class::new(format!("urn:t:{i}"))))
                .collect(),
        );
        let positive = C::ObjectSomeValuesFrom(p.clone(), Box::new(a.clone()));
        let copy = size_of::<C>() + super::super::dl_reduce::ce_retained_bytes(&positive);
        let ax = AxiomKind::DisjointClasses(
            vec![
                positive,
                C::ObjectSomeValuesFrom(p, Box::new(C::ObjectComplementOf(Box::new(a)))),
            ]
            .into(),
        );
        let axioms = Axioms::default();
        let mut it = Interner::new();
        let mut budget = PairBudget::new(Some(0), &axioms);
        let Err(Halt::Memory(base)) = budget.check(&it, 0) else {
            panic!("expected baseline")
        };
        budget.limit = Some(base + 2 * copy - 1);
        let polls = Cell::new(0);
        let mut norm = Norm {
            it: &mut it,
            rb: None,
            out: Out::default(),
            budget: Some(&mut budget),
            stop: &|| {
                polls.set(polls.get() + 1);
                polls.get() == 2
            },
            halt: None,
        };
        assert!(norm.axiom(&ax).is_err());
        assert_eq!(norm.halt, Some(Halt::Stopped));
        norm.stop = &|| false;
        norm.halt = None;
        assert!(norm.axiom(&ax).is_err());
        assert_eq!(norm.halt, Some(Halt::Memory(base + 2 * copy)));
        assert!(norm.out.subs.is_empty());
    }

    #[test]
    fn taxon_disjointness_matches_conditional_range_in_horn_session() {
        // Two distinct possible successors, independently present and in A.
        for edges in 0u8..4 {
            for members in 0u8..4 {
                let exists = edges & members != 0;
                let outside = edges & !members != 0;
                let all = (0..2).all(|i| edges & (1 << i) == 0 || members & (1 << i) != 0);
                assert_eq!(!(exists && outside), !exists || all);
            }
        }
        let disjoint = "DisjointClasses(ObjectSomeValuesFrom(:r :A) ObjectSomeValuesFrom(:r ObjectComplementOf(:A)))";
        let gci = "SubClassOf(ObjectSomeValuesFrom(:r :A) ObjectAllValuesFrom(:r :A))";
        for (facts, consistent) in [
            ("", true),
            (
                "ObjectPropertyAssertion(:r :x :a) ClassAssertion(:A :a)",
                true,
            ),
            (
                "ObjectPropertyAssertion(:r :x :b) ClassAssertion(ObjectComplementOf(:A) :b)",
                true,
            ),
            (
                "ObjectPropertyAssertion(:r :x :a) ClassAssertion(:A :a) ObjectPropertyAssertion(:r :x :b) ClassAssertion(ObjectComplementOf(:A) :b)",
                false,
            ),
            (
                "SubObjectPropertyOf(ObjectPropertyChain(:p :q) :r) ObjectPropertyAssertion(:p :x :y) ObjectPropertyAssertion(:q :y :a) ClassAssertion(:A :a) ObjectPropertyAssertion(:r :x :b) ClassAssertion(ObjectComplementOf(:A) :b)",
                false,
            ),
        ] {
            for rule in [disjoint, gci] {
                let rows = parsed(&format!("{rule} {facts}"));
                let kinds = rows.iter().map(|a| &a.kind).collect::<Vec<_>>();
                let session = certified::Session {
                    limits: &Limits {
                        threads: 4,
                        ..Default::default()
                    },
                    admitted: &Arc::new(AtomicUsize::new(0)),
                    peak: Cell::new(0),
                    held: 0,
                    defer: Cell::new(false),
                };
                let (ok, _, stats) = session
                    .exact(&mut Saturation::new(), &kinds, None, 0, true)
                    .unwrap()
                    .expect("complete Horn lower run");
                assert_eq!(ok, consistent, "{rule} {facts}");
                assert_eq!(stats.dl_work, 0);
            }
        }
    }
}
#[cfg(test)]
mod role_mask_tests {
    use super::*;

    fn append(blocks: &mut HolderBlocks, forward: &[(Role, Ex)], inverse: &[(Role, Ex)]) {
        blocks.all_at.push(blocks.all.len() as u32);
        blocks.all.extend_from_slice(forward);
        blocks.r3_len.push(forward.len() as u32);
        blocks.r3_roles_at.push(blocks.r3_roles.len() as u32);
        blocks.r3_roles_len.push(forward.len() as u32);
        blocks.r3_roles.extend(forward.iter().map(|p| p.0));
        blocks.r4_at.push(blocks.r4.len() as u32);
        blocks.r4.extend_from_slice(inverse);
    }

    fn finish(blocks: &mut HolderBlocks) {
        blocks.all_at.push(blocks.all.len() as u32);
        blocks.r4_at.push(blocks.r4.len() as u32);
    }

    #[test]
    fn ordered_shapes_share_positions_only_and_rebuild_after_absorption() {
        let mut blocks = HolderBlocks::default();
        append(&mut blocks, &[(0, 2), (0, 3), (1, 2)], &[(1, 2), (2, 3)]);
        append(&mut blocks, &[(0, 4), (0, 5), (1, 6)], &[(1, 3), (2, 4)]);
        // Same hash bucket, distinct final role.
        append(&mut blocks, &[(0, 2), (0, 3), (1025, 2)], &[]);
        finish(&mut blocks);
        let sup = [vec![0, 1], vec![0, 1], vec![], vec![3]];
        let build =
            |b: &HolderBlocks, s: &[Vec<Role>]| RoleMasks::build(b, s, |_| true, || true).unwrap();
        let m = build(&blocks, &sup);
        assert_eq!(m.offsets[0], m.offsets[1]);
        assert_eq!(m.get::<false>(1, 1), Some(7));
        assert_eq!(m.get::<false>(3, 1), Some(3));
        assert_eq!(m.get::<true>(1, 2), Some(2));
        assert_eq!(m.get::<true>(2, 3), Some(0));
        assert_eq!(m.get::<true>(3, 0), None);
        assert_eq!(m.get::<false>(1, 1025), None);
        assert_eq!(m.get::<false>(0, 0), None);
        blocks.apply_absorbed(&[0, 0, 0, HornIx::ABSORBED]);
        let next = build(&blocks, &[vec![], vec![], vec![], vec![]]);
        assert_eq!(next.get::<false>(1, 1), Some(2));
        assert_eq!(next.get::<false>(2, 1), Some(4));
        assert_eq!(next.get::<true>(1, 2), Some(2));
    }

    #[test]
    fn masks_match_both_ordered_scans_and_respect_admission() {
        let mut blocks = HolderBlocks::default();
        for n in 1..=33 {
            let forward: Vec<_> = (0..n).map(|i| (i / 2, i % 2)).collect();
            let inverse: Vec<_> = (0..n).map(|i| (i / 2 + 1, i % 2)).collect();
            append(&mut blocks, &forward, &inverse);
        }
        finish(&mut blocks);
        let mut sup: Vec<Vec<Role>> = (0..300).map(|i| vec![i]).collect();
        sup[0].clear();
        sup[1] = vec![0, 2];
        sup[3] = (0..18).collect();
        let mut bytes = 0;
        let masks = RoleMasks::build(
            &blocks,
            &sup,
            |b| {
                bytes += b;
                true
            },
            || true,
        )
        .unwrap();
        assert_eq!(
            bytes,
            masks.offsets.capacity() * 8 + masks.masks.capacity() * 4
        );
        assert!(bytes <= RoleMasks::LIMIT);
        assert!(RoleMasks::build(&blocks, &sup, |_| false, || true).is_none());
        assert!(RoleMasks::build(&blocks, &sup, |_| true, || false).is_none());
        for n in 1..=33 {
            for (r, row) in sup.iter().enumerate() {
                let r = r as Role;
                for (pairs, mask) in [
                    (blocks.r3_by_id(n), masks.get::<false>(n, r)),
                    (blocks.r4_by_id(n), masks.get::<true>(n, r)),
                ] {
                    if n <= 2 || n as usize > RoleMasks::MAX_LEN || r >= 256 {
                        assert_eq!(mask, None);
                        continue;
                    }
                    let expected = pairs.iter().enumerate().fold(0, |bits, (pos, &(s, _))| {
                        bits | (u32::from(super::super::saturate::role_sub_sup(r, row, s)) << pos)
                    });
                    assert_eq!(mask, Some(expected));
                }
            }
        }
    }

    #[test]
    fn masks_poll_before_matching_positions_and_across_empty_runs() {
        let pairs: Vec<_> = (0..32).map(|i| (i, i % 3)).collect();
        for mask in [0, 1, 1 << 31, 0xaaaaaaaa, u32::MAX] {
            for initial in 0..32 {
                let mut expected = Vec::new();
                for (pos, &(_, x)) in pairs.iter().enumerate() {
                    if pos + initial == 31 {
                        expected.push(None);
                    }
                    if mask & (1 << pos) != 0 {
                        expected.push(Some(x));
                    }
                }
                let mut visits = Vec::new();
                let mut work = initial;
                assert!(visit_mask::<32>(&pairs, mask, &mut work, |x| {
                    visits.push(x);
                    true
                }));
                assert_eq!(visits, expected);
                assert_eq!(work, initial + 32);
                assert!(!visit_mask::<32>(&pairs, mask, &mut work, |x| x.is_some()));
            }
        }
    }
}
