//! The in-place patch of a kept OWL 2 EL run's index (roadmap item 1365).
//!
//! A run kept by the EL rules whose edit holds eligible class axioms or named-individual
//! assertions patches the normalized axioms of the last run (roadmap item 1254). Its
//! index changes only where an expression starts or stops occurring negatively or
//! positively, where an inclusion appears or vanishes, where a disjointness set comes or
//! goes, or where named-individual assertions change the met individuals. [`Counts`]
//! holds, beside the index, how often each expression occurs in each polarity, counted
//! by the inclusions, sets and keys that name it at the top and by the expressions above
//! it that occur in that polarity, and the told pairs that come from elsewhere than an
//! inclusion. An edit moves the counts, and an expression whose count passes between
//! zero and one registers or drops the rules a build gives it, which then reach its
//! operands. The heads whose told subsumers, conjunctions or negative existential
//! restrictions change write their new lists in place when they fit and at the end of
//! the array when they do not, and the array is compacted at the start of a later patch
//! once more than half of it is out of use. The disjointness table is grouped again when
//! the edit changes a set, since every set after a removed one takes a lower number. The
//! patched index reads the same rules as a build over the same axioms and interner.

use super::super::dl_clause::hash_table_grow_bound;
use super::super::dl_rules::sort_polled_keys;
use super::super::{Error, PhysHashMap};
use super::{BOTTOM, Ex, Halt, Head, Index, Interner, NO_HEAD, Node, Role, Span, TOP};
use rustc_hash::FxHashMap;

/// The occurrence counts of an index that a kept OWL 2 EL run patches.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Counts {
    /// for each expression, its negative occurrences: the inclusions with it on the
    /// left, the disjointness sets and keys with it as a member, and the expressions
    /// with it as an operand that occur negatively
    pub(in crate::classify) neg: Vec<u32>,
    /// for each expression, its positive occurrences: the inclusions with it on the
    /// right, the role ranges and the ranges that hold everywhere, and the expressions
    /// with it as an operand that occur positively. The range of a role is always
    /// positive, so a positive existential restriction does not count its range.
    pub(in crate::classify) pos: Vec<u32>,
    /// the told pairs that come from elsewhere than an inclusion, by how many sources
    /// give each; tracked with physical capacity so hashbrown tombstones never
    /// undercount resident memory or growth admission
    pub(in crate::classify) extra: PhysHashMap<(Ex, Ex), u32>,
    /// the inclusions `{a} ⊑ ∃r.{b}` over a role with a range, by the restriction, whose
    /// successor is then `b` itself ([`asserted_pair`])
    pub(in crate::classify) asserted: PhysHashMap<Ex, u32>,
    /// the entries of the told, conjunction and existential arrays outside every head's
    /// span
    pub(in crate::classify) garbage: [usize; 3],
    /// the roles and the data values of the interner when the index was built, which a
    /// patch may not add to
    roles: usize,
    vals: usize,
}

impl Counts {
    /// The bytes the counts hold, including the boxed struct and physical capacity of
    /// the extra-source map.
    pub fn bytes(&self) -> usize {
        self.neg
            .capacity()
            .saturating_add(self.pos.capacity())
            .saturating_mul(4)
            .saturating_add(self.extra.table_bytes())
            .saturating_add(self.asserted.table_bytes())
            .saturating_add(std::mem::size_of::<Counts>())
    }

    /// Upper bound on the heap bytes allocated by [`Counts::of`] for `nodes` expressions
    /// and at most `max_extra` non-inclusion told pairs and `max_asserted` restrictions
    /// that an individual's assertion tells over a role with a range.
    pub(super) fn build_bytes(
        nodes: usize,
        max_extra: usize,
        max_asserted: usize,
    ) -> Option<usize> {
        let vecs = nodes.checked_mul(8)?;
        let extra = super::super::dl_clause::checked_hash_table_bytes(
            max_extra,
            std::mem::size_of::<((Ex, Ex), u32)>(),
        )?;
        let asserted = super::super::dl_clause::checked_hash_table_bytes(
            max_asserted,
            std::mem::size_of::<(Ex, u32)>(),
        )?;
        vecs.checked_add(extra)?
            .checked_add(asserted)?
            .checked_add(std::mem::size_of::<Counts>())
    }

    /// The counts of the index `ix` built over `ax`, with `extra_told` the non-inclusion
    /// told pairs emitted by the builder (reflexive-role ranges are read directly from
    /// `ix.roles`) and `max_asserted` the number of restrictions that the builder gave
    /// an individual as their successor. `Ok(None)` when an expression has an operand above it, which no
    /// interner gives.
    pub(super) fn of(
        ax: &super::Axioms,
        ix: &Index,
        it: &Interner,
        extra_told: &[(Ex, Ex)],
        max_asserted: usize,
        stop: &dyn Fn() -> bool,
    ) -> Result<Option<Counts>, Halt> {
        let mut work = 0usize;
        let mut check_stop = |n: usize| -> Result<(), Halt> {
            let before = work / POLL_STEP;
            work = work.saturating_add(n);
            if work / POLL_STEP != before && stop() {
                return Err(Halt::Stopped);
            }
            Ok(())
        };
        let n = it.nodes.len();
        let mut neg = vec![0u32; n];
        let mut pos = vec![0u32; n];
        let mut asserted: PhysHashMap<Ex, u32> = PhysHashMap::with_capacity(max_asserted);
        for &(a, c) in &ax.subs {
            check_stop(1)?;
            neg[a as usize] += 1;
            pos[c as usize] += 1;
            if asserted_pair(&ix.roles, it, a, c) {
                if let Some(n) = asserted.get_mut(&c) {
                    *n += 1;
                } else {
                    asserted.insert(c, 1);
                }
            }
        }
        for set in &ax.disjoint {
            check_stop(1)?;
            for &e in set {
                check_stop(1)?;
                neg[e as usize] += 1;
            }
        }
        for k in &ax.keys {
            check_stop(1)?;
            neg[k.class as usize] += 1;
        }
        for c in &ix.roles.range {
            check_stop(1)?;
            if let Some(c) = *c {
                pos[c as usize] += 1;
            }
        }
        let mut everywhere_count = 0usize;
        for &r in &ix.roles.reflexive {
            check_stop(1)?;
            if let Some(c) = ix.roles.range[r as usize] {
                pos[c as usize] += 1;
                everywhere_count += 1;
            }
        }
        // an operand is interned before the expressions above it, so one pass from the
        // last expression counts every edge once its parent's count is final
        for e in (0..n).rev() {
            check_stop(1)?;
            let (nn, pp) = (neg[e] > 0, pos[e] > 0);
            if !nn && !pp {
                continue;
            }
            match it.nodes[e] {
                Node::Conj(a, b) => {
                    if a as usize >= e || b as usize >= e {
                        return Ok(None);
                    }
                    if nn {
                        neg[a as usize] += 1;
                        neg[b as usize] += 1;
                    }
                    if pp {
                        pos[a as usize] += 1;
                        pos[b as usize] += 1;
                    }
                }
                Node::Exist(_, f) => {
                    if f as usize >= e {
                        return Ok(None);
                    }
                    if nn {
                        neg[f as usize] += 1;
                    }
                    if pp {
                        pos[f as usize] += 1;
                    }
                }
                Node::Forall(_, f) => {
                    if f as usize >= e {
                        return Ok(None);
                    }
                    if pp {
                        pos[f as usize] += 1;
                    }
                }
                _ => {}
            }
        }
        let max_extra = everywhere_count.saturating_add(extra_told.len());
        let mut counted: PhysHashMap<(Ex, Ex), u32> = PhysHashMap::with_capacity(max_extra);
        let mut add_extra = |p: (Ex, Ex)| {
            if let Some(c) = counted.get_mut(&p) {
                *c += 1;
            } else {
                counted.insert(p, 1);
            }
        };
        for &r in &ix.roles.reflexive {
            check_stop(1)?;
            if let Some(c) = ix.roles.range[r as usize] {
                add_extra((TOP, c));
            }
        }
        for &p in extra_told {
            check_stop(1)?;
            add_extra(p);
        }
        Ok(Some(Counts {
            neg,
            pos,
            extra: counted,
            asserted,
            garbage: [0; 3],
            roles: it.roles.len(),
            vals: it.vals.len(),
        }))
    }
}

/// Whether the inclusion `a ⊑ c` tells an individual an existential restriction of an
/// individual `b` over a role with a range, as a property assertion over the role does.
/// The restriction then has `b` as its successor, and `b` is told the range (roadmap item
/// 1025).
pub(super) fn asserted_pair(roles: &super::Roles, it: &Interner, a: Ex, c: Ex) -> bool {
    matches!(it.nodes[a as usize], Node::Nominal(_))
        && matches!(
            it.nodes[c as usize],
            Node::Exist(r, f)
                if matches!(it.nodes[f as usize], Node::Nominal(_))
                    && roles.range.get(r as usize).copied().flatten().is_some()
        )
}

/// What a patchable edit of class axioms or named-individual assertions changes in the
/// normalized axioms that the index reads.
pub struct Edit<'a> {
    /// the inclusions of the removed axioms, once for each axiom that gave them
    pub gone: &'a [(Ex, Ex)],
    /// the inclusions of the added axioms
    pub new: &'a [(Ex, Ex)],
    /// the disjointness sets of the removed and the added axioms
    pub gone_sets: &'a [Vec<Ex>],
    pub new_sets: &'a [Vec<Ex>],
    /// the inclusions `a ⊑ c` with `a ≠ c` that the edit makes appear (`true`) or
    /// vanish among the held axioms, sorted and unique by pair
    pub toggles: &'a [((Ex, Ex), bool)],
    /// the disjointness sets of the held axioms after the edit, in their order, when the
    /// edit changes them
    pub sets: Option<&'a [Vec<Ex>]>,
    /// whether the patch gives the expressions whose rules it changed, which only a run
    /// that reads them in place of a comparison of two indexes asks for, so that a run
    /// that does not compares no lists (roadmap item 1365)
    pub emit: bool,
    /// whether the patch records the exact newly added monotone rules on pre-existing
    /// heads (`< old_len`) for differential additive EL+ saturation (requires
    /// `gone.is_empty() && gone_sets.is_empty()`)
    pub emit_additive: bool,
    /// whether an axiom of the edit names an individual, so that the individuals the
    /// normalization met may have changed and the patch reads them again
    pub nominals: bool,
}

/// Exact monotone rules added by a purely additive [`Index::patch`] on expressions that
/// existed before the patch (`< heads`), allowing differential additive EL+ saturation
/// to seed only affected contexts without clearing or re-saturating them.
#[derive(Debug, Default)]
pub(in crate::classify) struct AdditiveDelta {
    /// Newly added told subsumptions `(lhs, rhs)` with `lhs < heads`.
    pub told: Vec<(Ex, Ex)>,
    /// Newly added negative conjunction rules `(a, b, conj_ex)` with `a < heads && b < heads`.
    pub conj: Vec<(Ex, Ex, Ex)>,
    /// Newly added negative existential rules `(filler, role, exist_ex)` with `filler < heads`.
    pub exist: Vec<(Ex, Role, Ex)>,
    /// Existing `Node::Exist(role, _)` expressions (`e < heads`) whose `succ` changed to `new_succ`.
    pub succ_changed: Vec<(Ex, Role, Ex)>,
    /// Starting index of newly appended disjointness sets (`usize::MAX` if none added).
    pub new_disjoint_from: usize,
}

impl AdditiveDelta {
    /// Physical heap bytes held by this additive delta.
    pub(in crate::classify) fn bytes(&self) -> usize {
        self.told
            .capacity()
            .saturating_mul(std::mem::size_of::<(Ex, Ex)>())
            .saturating_add(
                self.conj
                    .capacity()
                    .saturating_mul(std::mem::size_of::<(Ex, Ex, Ex)>()),
            )
            .saturating_add(
                self.exist
                    .capacity()
                    .saturating_mul(std::mem::size_of::<(Ex, Role, Ex)>()),
            )
            .saturating_add(
                self.succ_changed
                    .capacity()
                    .saturating_mul(std::mem::size_of::<(Ex, Role, Ex)>()),
            )
    }
}

/// What a patch gives a run that reads its changes in place of a comparison of two
/// indexes (roadmap item 1365).
#[derive(Debug, Default)]
pub struct Patched {
    /// the head count of the index before the patch
    pub heads: usize,
    /// the expressions of the index before the patch whose rules the patch changed,
    /// sorted
    pub changed: Vec<Ex>,
    /// the individuals of the index before the patch that the normalization no longer
    /// meets, sorted
    pub dead_nominals: Vec<Ex>,
    /// the roles whose negative `ObjectHasSelf` restriction the patch registered or
    /// dropped, sorted (roadmap item 1259)
    pub changed_selfs: Vec<Role>,
    /// whether the patch turned [`Index::nominal_selfs`] on, so that contexts without a
    /// changed expression miss the links to individuals that close loops
    pub nominal_selfs_gained: bool,
    /// exact monotone rules added when `Edit::emit_additive` was requested
    pub(in crate::classify) additive: Option<AdditiveDelta>,
}

/// A change to one entry of one head's list.
type Change<T> = (Ex, T, bool);

/// Why a patch did not apply. The index and its counts are then out of step, and the
/// caller drops them and builds the index.
#[derive(Debug, PartialEq, Eq)]
pub enum Miss {
    /// the index keeps no counts, or the edit reaches what the patch does not cover
    Uncovered,
    /// a count would pass below zero, so the counts do not hold what the edit removes
    Underflow,
    /// the run's deadline or cancellation came, or its memory budget refused
    Halt(Error),
}

/// The polls and the admission of what a patch allocates.
struct Ctl<'a> {
    work: usize,
    poll: &'a dyn Fn() -> Result<(), Error>,
    admit: &'a mut dyn FnMut(usize) -> Result<(), Error>,
}

/// The bytes a patch would need past what any count of bytes holds.
fn overflow() -> Miss {
    Miss::Halt(Error::Memory {
        limit: usize::MAX,
        used: usize::MAX,
    })
}

#[cfg(test)]
thread_local! {
    /// The polls of index patches on this thread.
    pub(in crate::classify) static PATCH_POLLS: std::cell::Cell<usize> =
        const { std::cell::Cell::new(0) };
    /// The bytes that index patches on this thread admitted.
    pub(in crate::classify) static PATCH_ADMITTED: std::cell::Cell<usize> =
        const { std::cell::Cell::new(0) };
    /// Set by a test to make the next admission of an index patch refuse, as a memory
    /// budget does.
    pub(in crate::classify) static PATCH_REFUSE: std::cell::Cell<bool> =
        const { std::cell::Cell::new(false) };
    /// Set by a test to make index patches on this thread check the expressions they
    /// give as changed against a comparison of a copy of the index before the patch
    /// with the index after it.
    pub(in crate::classify) static CHECK_CHANGED: std::cell::Cell<bool> =
        const { std::cell::Cell::new(false) };
    /// Set by a test to make the next index patch on this thread miss once it has
    /// changed the index, as a patch that finds its counts out of step does.
    pub(in crate::classify) static PATCH_MISS: std::cell::Cell<bool> =
        const { std::cell::Cell::new(false) };
    /// The admissions of index patches on this thread that the build's budget refused.
    pub(in crate::classify) static PATCH_BUDGET_REFUSALS: std::cell::Cell<usize> =
        const { std::cell::Cell::new(0) };
    /// Set while an index patch on this thread reads the individuals that the
    /// normalization meets after an edit that names one.
    static IN_REREAD: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// The polls of index patches on this thread inside the read of the met individuals.
    pub(in crate::classify) static REREAD_POLLS: std::cell::Cell<usize> =
        const { std::cell::Cell::new(0) };
    /// Set by a test to make the next admission inside the read of the met individuals
    /// refuse, as a memory budget does.
    pub(in crate::classify) static REREAD_REFUSE: std::cell::Cell<bool> =
        const { std::cell::Cell::new(false) };
    /// The counted builds on this thread whose optional [`Counts`] allocation was
    /// refused by the build budget before allocating.
    pub(in crate::classify) static COUNTS_BUILD_REFUSALS: std::cell::Cell<usize> =
        const { std::cell::Cell::new(0) };
    /// The polls executed inside the [`Index::patch_covers`] preflight on this thread.
    pub(in crate::classify) static PREFLIGHT_POLLS: std::cell::Cell<usize> =
        const { std::cell::Cell::new(0) };
}

/// Marks the read of the met individuals for the test hooks until it drops.
#[cfg(test)]
struct Reread;

#[cfg(test)]
impl Reread {
    fn enter() -> Self {
        IN_REREAD.with(|c| c.set(true));
        Reread
    }
}

#[cfg(test)]
impl Drop for Reread {
    fn drop(&mut self) {
        IN_REREAD.with(|c| c.set(false));
    }
}

impl Ctl<'_> {
    /// Counts `n` units of work and polls once each [`POLL_STEP`] units.
    fn tick(&mut self, n: usize) -> Result<(), Miss> {
        let before = self.work / POLL_STEP;
        self.work = self.work.saturating_add(n);
        if self.work / POLL_STEP != before {
            #[cfg(test)]
            {
                PATCH_POLLS.with(|c| c.set(c.get() + 1));
                if IN_REREAD.with(|c| c.get()) {
                    REREAD_POLLS.with(|c| c.set(c.get() + 1));
                }
            }
            (self.poll)().map_err(Miss::Halt)?;
        }
        Ok(())
    }

    /// Admits `bytes` before the patch allocates them. The admitted bytes stay counted
    /// to the end of the patch, so a buffer that grows counts each of its sizes.
    fn admit(&mut self, bytes: Option<usize>) -> Result<(), Miss> {
        let bytes = bytes.ok_or_else(overflow)?;
        if bytes == 0 {
            return Ok(());
        }
        #[cfg(test)]
        {
            if PATCH_REFUSE.with(|c| c.replace(false))
                || (IN_REREAD.with(|c| c.get()) && REREAD_REFUSE.with(|c| c.replace(false)))
            {
                return Err(Miss::Halt(Error::Memory {
                    limit: 0,
                    used: bytes,
                }));
            }
            PATCH_ADMITTED.with(|c| c.set(c.get().saturating_add(bytes)));
        }
        (self.admit)(bytes).map_err(Miss::Halt)
    }

    /// Makes room in `v` for `add` more entries, admitting a larger buffer first.
    fn room<T>(&mut self, v: &mut Vec<T>, add: usize) -> Result<(), Miss> {
        let need = v.len().checked_add(add).ok_or_else(overflow)?;
        if need <= v.capacity() {
            return Ok(());
        }
        let want = need.max(v.capacity().saturating_mul(2)).max(4);
        self.admit(want.checked_mul(std::mem::size_of::<T>()))?;
        v.reserve_exact(want - v.len());
        Ok(())
    }

    /// Makes room in `m` for one more key, admitting the larger table first.
    fn room_map<K, V>(&mut self, m: &FxHashMap<K, V>) -> Result<(), Miss> {
        self.admit(hash_table_grow_bound(
            m.len(),
            m.capacity(),
            1,
            std::mem::size_of::<(K, V)>(),
        ))
    }

    /// Makes room in a retained [`PhysHashMap`] for one more key, admitting the larger
    /// table first using its physical table capacity so tombstones never undercount.
    fn room_phys_map<K: Eq + std::hash::Hash, V>(
        &mut self,
        m: &PhysHashMap<K, V>,
    ) -> Result<(), Miss> {
        self.admit(m.grow_bound(1))
    }
}

struct Patch<'a> {
    ix: &'a mut Index,
    told: Vec<Change<Ex>>,
    conj: Vec<Change<(Ex, Ex)>>,
    exist: Vec<Change<(Role, Ex)>>,
    extra: FxHashMap<(Ex, Ex), i64>,
    /// the `ObjectHasSelf` restrictions whose negative count passed between zero and one
    selfs: Vec<(Role, Ex)>,
    /// the restrictions of an individual over a role with a range that the edit counts,
    /// and whether an individual's assertion told each before the patch, whose
    /// successors the patch settles once every count is final
    settle: FxHashMap<Ex, bool>,
    stack: Vec<Ex>,
    ctl: Ctl<'a>,
    /// the heads of the index before the patch whose changes the patch gives, none
    /// when the run does not read them
    old_len: usize,
    /// the heads of the index before the patch when recording an additive delta, or 0
    additive_old_len: usize,
    /// the expressions of the index before the patch whose rules the patch changed
    changed: Vec<Ex>,
    /// existing `Node::Exist(r, _)` expressions whose `succ` changed during an additive patch
    succ_changed: Vec<(Ex, Role, Ex)>,
}

/// The work between two polls of a patch.
pub(super) const POLL_STEP: usize = if cfg!(test) { 16 } else { 4096 };

impl Patch<'_> {
    fn counts(&mut self) -> &mut Counts {
        self.ix
            .counts
            .as_mut()
            .expect("a patched index keeps counts")
    }

    fn push<T>(ctl: &mut Ctl<'_>, v: &mut Vec<T>, x: T) -> Result<(), Miss> {
        ctl.room(v, 1)?;
        v.push(x);
        Ok(())
    }

    /// One more negative occurrence of `root`, which registers what a negative
    /// expression gives at each expression whose count leaves zero.
    fn neg_inc(&mut self, root: Ex, it: &Interner) -> Result<(), Miss> {
        Self::push(&mut self.ctl, &mut self.stack, root)?;
        while let Some(e) = self.stack.pop() {
            self.ctl.tick(1)?;
            let c = &mut self.counts().neg[e as usize];
            *c += 1;
            if *c > 1 {
                continue;
            }
            match it.nodes[e as usize] {
                Node::Conj(a, b) => {
                    Self::push(&mut self.ctl, &mut self.conj, (a, (b, e), true))?;
                    Self::push(&mut self.ctl, &mut self.conj, (b, (a, e), true))?;
                    Self::push(&mut self.ctl, &mut self.stack, b)?;
                    Self::push(&mut self.ctl, &mut self.stack, a)?;
                }
                Node::Exist(r, f) => {
                    Self::push(&mut self.ctl, &mut self.exist, (f, (r, e), true))?;
                    Self::push(&mut self.ctl, &mut self.stack, f)?;
                }
                Node::SelfLoop(r) => Self::push(&mut self.ctl, &mut self.selfs, (r, e))?,
                Node::Class(_) | Node::Nominal(_) | Node::Top | Node::Bottom => {}
                _ => return Err(Miss::Uncovered),
            }
        }
        Ok(())
    }

    /// One negative occurrence of `root` less.
    fn neg_dec(&mut self, root: Ex, it: &Interner) -> Result<(), Miss> {
        Self::push(&mut self.ctl, &mut self.stack, root)?;
        while let Some(e) = self.stack.pop() {
            self.ctl.tick(1)?;
            let c = &mut self.counts().neg[e as usize];
            if *c == 0 {
                return Err(Miss::Underflow);
            }
            *c -= 1;
            if *c > 0 {
                continue;
            }
            match it.nodes[e as usize] {
                Node::Conj(a, b) => {
                    Self::push(&mut self.ctl, &mut self.conj, (a, (b, e), false))?;
                    Self::push(&mut self.ctl, &mut self.conj, (b, (a, e), false))?;
                    Self::push(&mut self.ctl, &mut self.stack, b)?;
                    Self::push(&mut self.ctl, &mut self.stack, a)?;
                }
                Node::Exist(r, f) => {
                    Self::push(&mut self.ctl, &mut self.exist, (f, (r, e), false))?;
                    Self::push(&mut self.ctl, &mut self.stack, f)?;
                }
                Node::SelfLoop(r) => Self::push(&mut self.ctl, &mut self.selfs, (r, e))?,
                Node::Class(_) | Node::Nominal(_) | Node::Top | Node::Bottom => {}
                _ => return Err(Miss::Uncovered),
            }
        }
        Ok(())
    }

    /// Moves the told pair `pair`, which comes from elsewhere than an inclusion, by `d`.
    fn told_elsewhere(&mut self, pair: (Ex, Ex), d: i64) -> Result<(), Miss> {
        if !self.extra.contains_key(&pair) {
            self.ctl.room_map(&self.extra)?;
        }
        *self.extra.entry(pair).or_insert(0) += d;
        Ok(())
    }

    /// Moves the empty-role bottom pair of `e` by `d`.
    fn bottom(&mut self, e: Ex, d: i64) -> Result<(), Miss> {
        self.told_elsewhere((e, BOTTOM), d)
    }

    /// Leaves the successor of `e`, a restriction of an individual over a role with a
    /// range, to [`Patch::settle_successors`], before the patch moves its counts.
    fn unsettle(&mut self, e: Ex) -> Result<(), Miss> {
        if !self.settle.contains_key(&e) {
            let was = self.counts().asserted.contains_key(&e);
            self.ctl.room_map(&self.settle)?;
            self.settle.insert(e, was);
        }
        Ok(())
    }

    /// One more (`on`) or one less inclusion that tells an individual the restriction
    /// `e` of another over a role with a range.
    fn assert_moved(&mut self, e: Ex, on: bool) -> Result<(), Miss> {
        self.unsettle(e)?;
        let Patch { ix, ctl, .. } = self;
        let asserted = &mut ix
            .counts
            .as_mut()
            .expect("a patched index keeps counts")
            .asserted;
        match (asserted.get_mut(&e), on) {
            (Some(n), true) => *n = n.checked_add(1).ok_or_else(overflow)?,
            (None, true) => {
                ctl.room_phys_map(asserted)?;
                asserted.insert(e, 1);
            }
            (Some(n), false) if *n > 1 => *n -= 1,
            (Some(_), false) => {
                asserted.remove(&e);
            }
            (None, false) => return Err(Miss::Underflow),
        }
        Ok(())
    }

    /// Gives each restriction that [`Patch::unsettle`] left the successor that a build
    /// gives it, the individual when an assertion tells it and the individual in the
    /// role's range when only class axioms do, and tells the individual the range when
    /// the first assertion comes, or no longer when the last one goes.
    fn settle_successors(&mut self, it: &mut Interner) -> Result<(), Miss> {
        let settle = std::mem::take(&mut self.settle);
        let mut order: Vec<(Ex, bool)> = Vec::new();
        self.ctl.room(&mut order, settle.len())?;
        order.extend(settle);
        // in the order of the ids, so that what the patch interns does not follow a table
        sort_polled_keys(&mut order, &mut |work| self.ctl.tick(work))?;
        for (e, was) in order {
            self.ctl.tick(1)?;
            let Node::Exist(r, f) = it.nodes[e as usize] else {
                return Err(Miss::Uncovered);
            };
            let Some(range) = self.ix.roles.range.get(r as usize).copied().flatten() else {
                return Err(Miss::Uncovered);
            };
            let now = self.counts().asserted.contains_key(&e);
            let positive = self.counts().pos[e as usize] > 0;
            if now && !positive {
                return Err(Miss::Underflow);
            }
            let succ = if now || !positive {
                f
            } else {
                it.conj(f, range)
            };
            self.set_succ(e, succ, it)?;
            if now != was && f != range {
                self.told_elsewhere((f, range), if now { 1 } else { -1 })?;
            }
        }
        Ok(())
    }

    /// Registers the negative `ObjectHasSelf` restrictions that the edit brings and
    /// drops those it takes, and gives their roles, sorted.
    fn settle_selfs(&mut self) -> Result<Vec<Role>, Miss> {
        let mut touched = std::mem::take(&mut self.selfs);
        let mut roles: Vec<Role> = Vec::new();
        if touched.is_empty() {
            return Ok(roles);
        }
        sort_polled_keys(&mut touched, &mut |work| self.ctl.tick(work))?;
        touched.dedup();
        let Patch { ix, ctl, .. } = self;
        let neg = &ix
            .counts
            .as_ref()
            .expect("a patched index keeps counts")
            .neg;
        let selfs = &mut ix.selfs;
        // an expression that the edit moves from one axiom to another stays as it is
        let mut write = 0;
        for read in 0..touched.len() {
            ctl.tick(1)?;
            let pair = touched[read];
            if (neg[pair.1 as usize] > 0) != selfs.binary_search(&pair).is_ok() {
                touched[write] = pair;
                write += 1;
            }
        }
        touched.truncate(write);
        if touched.is_empty() {
            return Ok(roles);
        }
        let held = selfs.len();
        let mut work = Ok(());
        selfs.retain(|pair| {
            if work.is_ok() {
                work = ctl.tick(1);
            }
            touched.binary_search(pair).is_err()
        });
        work?;
        // those that were not held come
        let gone = held - selfs.len();
        ctl.room(selfs, touched.len() - gone)?;
        ctl.room(&mut roles, touched.len())?;
        for &(r, e) in &touched {
            ctl.tick(1)?;
            if neg[e as usize] > 0 {
                selfs.push((r, e));
            }
            roles.push(r);
        }
        sort_polled_keys(selfs, &mut |work| ctl.tick(work))?;
        roles.dedup();
        Ok(roles)
    }

    /// One more positive occurrence of `root`, which gives each existential restriction
    /// whose count leaves zero its successor context and, over an empty role, the
    /// bottom class.
    fn pos_inc(&mut self, root: Ex, it: &mut Interner) -> Result<(), Miss> {
        Self::push(&mut self.ctl, &mut self.stack, root)?;
        while let Some(e) = self.stack.pop() {
            self.ctl.tick(1)?;
            let c = &mut self.counts().pos[e as usize];
            *c += 1;
            if *c > 1 {
                continue;
            }
            match it.nodes[e as usize] {
                Node::Conj(a, b) => {
                    Self::push(&mut self.ctl, &mut self.stack, b)?;
                    Self::push(&mut self.ctl, &mut self.stack, a)?;
                }
                Node::Exist(r, f) => {
                    Self::push(&mut self.ctl, &mut self.stack, f)?;
                    if self.ix.roles.is_empty_role(r) {
                        self.bottom(e, 1)?;
                    }
                    match self.ix.roles.range.get(r as usize).copied().flatten() {
                        // the successor of a restriction of an individual depends on
                        // whether an assertion tells it
                        Some(_) if matches!(it.nodes[f as usize], Node::Nominal(_)) => {
                            self.unsettle(e)?;
                        }
                        Some(range) => {
                            let succ = it.conj(f, range);
                            self.set_succ(e, succ, it)?;
                        }
                        None => self.set_succ(e, f, it)?,
                    }
                }
                Node::SelfLoop(r) => {
                    if self.ix.roles.is_empty_role(r) {
                        self.bottom(e, 1)?;
                    }
                }
                Node::Class(_) | Node::Nominal(_) | Node::Top | Node::Bottom => {}
                _ => return Err(Miss::Uncovered),
            }
        }
        Ok(())
    }

    /// One positive occurrence of `root` less.
    fn pos_dec(&mut self, root: Ex, it: &Interner) -> Result<(), Miss> {
        Self::push(&mut self.ctl, &mut self.stack, root)?;
        while let Some(e) = self.stack.pop() {
            self.ctl.tick(1)?;
            let c = &mut self.counts().pos[e as usize];
            if *c == 0 {
                return Err(Miss::Underflow);
            }
            *c -= 1;
            if *c > 0 {
                continue;
            }
            match it.nodes[e as usize] {
                Node::Conj(a, b) => {
                    Self::push(&mut self.ctl, &mut self.stack, b)?;
                    Self::push(&mut self.ctl, &mut self.stack, a)?;
                }
                Node::Exist(r, f) => {
                    Self::push(&mut self.ctl, &mut self.stack, f)?;
                    if self.ix.roles.is_empty_role(r) {
                        self.bottom(e, -1)?;
                    }
                    let ranged = self.ix.roles.range.get(r as usize).copied().flatten();
                    if ranged.is_some() && matches!(it.nodes[f as usize], Node::Nominal(_)) {
                        self.unsettle(e)?;
                    } else {
                        self.set_succ(e, f, it)?;
                    }
                }
                Node::SelfLoop(r) => {
                    if self.ix.roles.is_empty_role(r) {
                        self.bottom(e, -1)?;
                    }
                }
                Node::Class(_) | Node::Nominal(_) | Node::Top | Node::Bottom => {}
                _ => return Err(Miss::Uncovered),
            }
        }
        Ok(())
    }

    /// Sets the successor of `e`, growing the heads to an expression the patch interned.
    fn set_succ(&mut self, e: Ex, succ: Ex, it: &Interner) -> Result<(), Miss> {
        grow_heads(&mut self.ix.heads, it, &mut self.ctl)?;
        let prev = self.ix.heads[e as usize].succ;
        if prev != succ {
            if (e as usize) < self.old_len {
                Self::push(&mut self.ctl, &mut self.changed, e)?;
            }
            if (e as usize) < self.additive_old_len
                && let Node::Exist(r, _) = it.nodes[e as usize]
            {
                Self::push(&mut self.ctl, &mut self.succ_changed, (e, r, succ))?;
            }
            self.ix.heads[e as usize].succ = succ;
        }
        Ok(())
    }
}

/// The head that a build gives an expression with no rules.
fn bare(node: Node) -> Head {
    Head {
        node,
        succ: match node {
            Node::Exist(_, f) => f,
            _ => TOP,
        },
        ..NO_HEAD
    }
}

/// Grows `heads` to the interner's expressions with the heads a build gives them.
fn grow_heads(heads: &mut Vec<Head>, it: &Interner, ctl: &mut Ctl<'_>) -> Result<(), Miss> {
    let from = heads.len();
    if from < it.nodes.len() {
        ctl.room(heads, it.nodes.len() - from)?;
        for chunk in it.nodes[from..].chunks(POLL_STEP) {
            ctl.tick(chunk.len())?;
            heads.extend(chunk.iter().map(|&n| bare(n)));
        }
    }
    Ok(())
}

/// Builds a [`Span`] for `len` entries starting at `start` when both `start` and the
/// exclusive endpoint `start + len` fit in `u32`, which [`Span::of`] adds in `u32`.
fn checked_span(start: usize, len: usize) -> Option<Span> {
    let start_u32 = u32::try_from(start).ok()?;
    let len_u32 = u32::try_from(len).ok()?;
    start_u32.checked_add(len_u32)?;
    Some(Span {
        start: if len_u32 == 0 { 0 } else { start_u32 },
        len: len_u32,
    })
}

/// What a spill of `new` entries onto a flat array needs before writing: append in
/// place, compact via [`relayout`] first, or fall back to a full build because even
/// after compaction the spilled span's 32-bit endpoint would overflow.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SpillPlan {
    Append,
    Relayout,
    Rebuild,
}

fn spill_plan(flat_len: usize, flat_cap: usize, garbage: usize, new: usize) -> SpillPlan {
    let live = flat_len.saturating_sub(garbage);
    let direct_end = flat_len.checked_add(new);
    if checked_span(flat_len, new).is_some() && direct_end.is_some_and(|end| end <= flat_cap) {
        return SpillPlan::Append;
    }
    if checked_span(live, new).is_some() {
        SpillPlan::Relayout
    } else {
        SpillPlan::Rebuild
    }
}

/// Applies the changes `ch`, sorted by head, to the lists of `table`. A head's new list
/// keeps the order a build gives it: sorted, and for the told subsumers without
/// repeats. It merges the head's sorted list with the head's sorted changes, so its work
/// follows the list and the changes, and it is written over the old one when it fits and
/// at the end otherwise.
#[allow(clippy::too_many_arguments)]
fn apply_table<T: Copy + Ord>(
    heads: &mut [Head],
    flat: &mut Vec<T>,
    garbage: &mut usize,
    ch: &mut [Change<T>],
    span: impl Fn(&mut Head) -> &mut Span,
    set: bool,
    ctl: &mut Ctl<'_>,
    old_len: usize,
    changed: &mut Vec<Ex>,
) -> Result<(), Miss> {
    // for one entry, its additions before its removals, since an expression the edit
    // registers and drops again gives both
    ch.sort_unstable_by_key(|&(h, v, on)| (h, v, !on));
    let mut list: Vec<T> = Vec::new();
    let mut i = 0;
    while i < ch.len() {
        let h = ch[i].0;
        let mut j = i;
        let mut adds = 0usize;
        while j < ch.len() && ch[j].0 == h {
            ctl.tick(1)?;
            if ch[j].2 {
                adds += 1;
            }
            j += 1;
        }
        let s = *span(&mut heads[h as usize]);
        {
            let old = s.of(flat);
            list.clear();
            ctl.room(&mut list, old.len().saturating_add(adds))?;
            let mut k = 0;
            let mut c = i;
            while c < j {
                let v = ch[c].1;
                let (mut on, mut off) = (0usize, 0usize);
                while c < j && ch[c].1 == v {
                    ctl.tick(1)?;
                    if ch[c].2 {
                        on += 1;
                    } else {
                        off += 1;
                    }
                    c += 1;
                }
                while k < old.len() && old[k] < v {
                    ctl.tick(1)?;
                    list.push(old[k]);
                    k += 1;
                }
                let mut present = 0usize;
                while k < old.len() && old[k] == v {
                    ctl.tick(1)?;
                    present += 1;
                    k += 1;
                }
                let held = if set {
                    usize::from(present > 0 || on > 0)
                } else {
                    present + on
                };
                let Some(now) = held.checked_sub(off) else {
                    return Err(Miss::Underflow);
                };
                for _ in 0..now {
                    ctl.tick(1)?;
                    list.push(v);
                }
            }
            for chunk in old[k..].chunks(POLL_STEP) {
                ctl.tick(chunk.len())?;
                list.extend_from_slice(chunk);
            }
            if (h as usize) < old_len {
                let mut differs = list.len() != old.len();
                if !differs {
                    for (a, b) in list.chunks(POLL_STEP).zip(old.chunks(POLL_STEP)) {
                        ctl.tick(a.len())?;
                        if a != b {
                            differs = true;
                            break;
                        }
                    }
                }
                if differs {
                    ctl.room(changed, 1)?;
                    changed.push(h);
                }
            }
        }
        let (old, new) = (s.len as usize, list.len());
        let new_span = if new <= old {
            let at = s.start as usize;
            let sp = checked_span(at, new).ok_or(Miss::Uncovered)?;
            for (off, chunk) in list.chunks(POLL_STEP).enumerate() {
                ctl.tick(chunk.len())?;
                let dst = at + off * POLL_STEP;
                flat[dst..dst + chunk.len()].copy_from_slice(chunk);
            }
            *garbage += old - new;
            sp
        } else {
            // a list that does not fit lays the array out again with some room to spare
            // rather than letting it double, and falls back to a full build when even
            // after compaction the spilled span's 32-bit endpoint would overflow
            match spill_plan(flat.len(), flat.capacity(), *garbage, new) {
                SpillPlan::Append => {}
                SpillPlan::Relayout => relayout(heads, flat, garbage, &span, new, ctl)?,
                SpillPlan::Rebuild => return Err(Miss::Uncovered),
            }
            let sp = checked_span(flat.len(), new).ok_or(Miss::Uncovered)?;
            for chunk in list.chunks(POLL_STEP) {
                ctl.tick(chunk.len())?;
                flat.extend_from_slice(chunk);
            }
            *garbage += old;
            sp
        };
        *span(&mut heads[h as usize]) = new_span;
        i = j;
    }
    Ok(())
}

/// Lays the lists of `table` out again in the order of the heads, as a build does,
/// once more than half of the array is out of use.
fn compact<T: Copy>(
    heads: &mut [Head],
    flat: &mut Vec<T>,
    garbage: &mut usize,
    span: impl Fn(&mut Head) -> &mut Span,
    ctl: &mut Ctl<'_>,
) -> Result<(), Miss> {
    if *garbage == 0 || *garbage * 2 <= flat.len() {
        return Ok(());
    }
    relayout(heads, flat, garbage, &span, 0, ctl)
}

/// Lays the lists of `table` out again in the order of the heads, with room for `more`
/// entries and an eighth of the live ones beside them, so that a patch that spills a
/// list neither doubles the array nor lays it out again at every edit. The new array is
/// admitted before it is allocated, while the old one is still live.
fn relayout<T: Copy>(
    heads: &mut [Head],
    flat: &mut Vec<T>,
    garbage: &mut usize,
    span: &impl Fn(&mut Head) -> &mut Span,
    more: usize,
    ctl: &mut Ctl<'_>,
) -> Result<(), Miss> {
    let live = flat.len() - *garbage;
    if checked_span(live, more).is_none() {
        return Err(Miss::Uncovered);
    }
    let cap = live
        .checked_add(more)
        .and_then(|n| n.checked_add(live / 8 + 64))
        .ok_or_else(overflow)?;
    ctl.admit(cap.checked_mul(std::mem::size_of::<T>()))?;
    let mut out = Vec::with_capacity(cap);
    for h in heads.iter_mut() {
        let s = *span(h);
        ctl.tick(1)?;
        let sp = checked_span(out.len(), s.len as usize).ok_or(Miss::Uncovered)?;
        for chunk in s.of(flat).chunks(POLL_STEP) {
            ctl.tick(chunk.len())?;
            out.extend_from_slice(chunk);
        }
        *span(h) = sp;
    }
    *flat = out;
    *garbage = 0;
    Ok(())
}

/// The disjointness table of the held sets `sets`, grouped by member as a build groups
/// it, with each head's span set. It polls over the heads and the members and admits
/// what it allocates first.
fn regroup(heads: &mut [Head], sets: &[Vec<Ex>], ctl: &mut Ctl<'_>) -> Result<Vec<u32>, Miss> {
    u32::try_from(sets.len()).map_err(|_| Miss::Uncovered)?;
    let mut total = 0usize;
    for set in sets {
        ctl.tick(1)?;
        total = total.checked_add(set.len()).ok_or_else(overflow)?;
    }
    u32::try_from(total).map_err(|_| Miss::Uncovered)?;
    ctl.admit(
        heads
            .len()
            .checked_add(total)
            .and_then(|n| n.checked_mul(4)),
    )?;
    let mut next = vec![0u32; heads.len()];
    for set in sets {
        ctl.tick(1)?;
        for chunk in set.chunks(POLL_STEP) {
            ctl.tick(chunk.len())?;
            for &e in chunk {
                next[e as usize] += 1;
            }
        }
    }
    let mut at = 0u32;
    for (k, c) in next.iter_mut().enumerate() {
        ctl.tick(1)?;
        let end = at.checked_add(*c).ok_or(Miss::Uncovered)?;
        heads[k].disj = Span {
            start: if *c == 0 { 0 } else { at },
            len: *c,
        };
        let start = at;
        at = end;
        *c = start;
    }
    let mut out = vec![0u32; total];
    for (s, set) in sets.iter().enumerate() {
        ctl.tick(1)?;
        for chunk in set.chunks(POLL_STEP) {
            ctl.tick(chunk.len())?;
            for &e in chunk {
                out[next[e as usize] as usize] = s as u32;
                next[e as usize] += 1;
            }
        }
    }
    Ok(out)
}

impl Index {
    /// Whether [`Index::patch`] may patch this index over the interner `it`, which the
    /// patch checks before it changes anything, so that a caller can keep the index
    /// as it is when it does not: the index has counts that agree with the interner's
    /// roles and data values, it has no rules of another tier, no checker components
    /// and no top roles, and the expressions interned since its build are classes,
    /// nominals, intersections, existential restrictions and self restrictions. Polls cancellation at
    /// bounded intervals over newly interned expressions.
    pub(in crate::classify) fn patch_covers(
        &self,
        it: &Interner,
        poll: &dyn Fn() -> Result<(), Error>,
    ) -> Result<bool, Error> {
        let covered = self.patch_tables_covered()
            && self.counts.as_ref().is_some_and(|c| {
                c.roles == it.roles.len()
                    && c.vals == it.vals.len()
                    && c.neg.len() == self.heads.len()
            });
        if !covered {
            return Ok(false);
        }
        // the expressions interned since the build, by the edit's normalization,
        // take the heads of expressions without rules, which only those the patch
        // covers do
        let added = &it.nodes[self.heads.len().min(it.nodes.len())..];
        for (i, n) in added.iter().enumerate() {
            if i.is_multiple_of(POLL_STEP) {
                #[cfg(test)]
                PREFLIGHT_POLLS.with(|c| c.set(c.get() + 1));
                poll()?;
            }
            if !matches!(
                n,
                Node::Class(_)
                    | Node::SelfLoop(_)
                    | Node::Nominal(_)
                    | Node::Conj(..)
                    | Node::Exist(..)
                    | Node::Top
                    | Node::Bottom
            ) {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// Whether the tables of this index that no patchable edit changes are ones
    /// that [`Index::patch`] covers: it has counts, no rules of another tier, no checker
    /// components, no top roles and no top-chain rules.
    pub(in crate::classify) fn patch_tables_covered(&self) -> bool {
        self.counts.is_some()
            && self.horn.is_none()
            && self.dl.is_none()
            && self.dt.is_none()
            && self.top_chain.is_none()
            && self.tops.iter().all(Option::is_none)
    }

    /// Patches the index of the last run of a kept OWL 2 EL run with a patchable edit of
    /// class axioms or named-individual assertions (roadmap item 1365), over the
    /// interner of the new run, whose normalization of the edit interned the edit's
    /// expressions. `has_sub` says whether the held axioms give an inclusion after the
    /// edit. It gives the expressions of the index before the patch whose successor,
    /// told subsumers, conjunctions, negative existential restrictions or disjointness
    /// sets the patch changed, sorted, together with `dead_nominals` when the edit names
    /// an individual, the roles of the negative self restrictions that came or went and
    /// the head count before the patch. The list holds every expression
    /// that [`Index::changed`] finds between the index before and after the patch, and
    /// may hold more members of disjointness sets that the edit removes and gives again.
    /// After an `Err` the index and its counts are out of step and the caller drops the
    /// index.
    pub(in crate::classify) fn patch(
        &mut self,
        edit: &Edit<'_>,
        has_sub: &dyn Fn((Ex, Ex)) -> bool,
        it: &mut Interner,
        poll: &dyn Fn() -> Result<(), Error>,
        admit: &mut dyn FnMut(usize) -> Result<(), Error>,
    ) -> Result<Patched, Miss> {
        if !self.patch_covers(it, poll).map_err(Miss::Halt)? {
            return Err(Miss::Uncovered);
        }
        // A patch moves and rewrites the lists of `exist`, so a patched index keeps no
        // shared copy of them, and its contexts copy what they propagate.
        self.exist_shared = FxHashMap::default();
        let mut ctl = Ctl {
            work: 0,
            poll,
            admit,
        };
        // the arrays that the last patches left half out of use are laid out again
        {
            let c = self.counts.as_mut().expect("counts");
            let [g_told, g_conj, g_exist] = &mut c.garbage;
            compact(
                &mut self.heads,
                &mut self.told,
                g_told,
                |h| &mut h.told,
                &mut ctl,
            )?;
            compact(
                &mut self.heads,
                &mut self.conj,
                g_conj,
                |h| &mut h.conj,
                &mut ctl,
            )?;
            compact(
                &mut self.heads,
                &mut self.exist,
                g_exist,
                |h| &mut h.exist,
                &mut ctl,
            )?;
        }
        let old_len = self.heads.len();
        // the heads below which the patch gives what it changed, none when the run
        // does not read the list
        let mark = if edit.emit { old_len } else { 0 };
        let emit_additive = edit.emit_additive && edit.gone.is_empty() && edit.gone_sets.is_empty();
        let additive_old_len = if emit_additive { old_len } else { 0 };
        grow_heads(&mut self.heads, it, &mut ctl)?;
        let n = it.nodes.len();
        {
            let c = self.counts.as_mut().expect("counts");
            for v in [&mut c.neg, &mut c.pos] {
                ctl.room(v, n.saturating_sub(v.len()))?;
                v.resize(n, 0);
            }
        }
        let mut p = Patch {
            ix: self,
            told: Vec::new(),
            conj: Vec::new(),
            exist: Vec::new(),
            extra: FxHashMap::default(),
            selfs: Vec::new(),
            settle: FxHashMap::default(),
            stack: Vec::new(),
            ctl,
            old_len: mark,
            additive_old_len,
            changed: Vec::new(),
            succ_changed: Vec::new(),
        };
        // the additions first, so that an expression that the edit moves from one axiom
        // to another keeps its rules
        for &(a, c) in edit.new {
            p.neg_inc(a, it)?;
            p.pos_inc(c, it)?;
            if asserted_pair(&p.ix.roles, it, a, c) {
                p.assert_moved(c, true)?;
            }
        }
        for &e in edit.new_sets.iter().flatten() {
            p.neg_inc(e, it)?;
        }
        for &(a, c) in edit.gone {
            p.neg_dec(a, it)?;
            p.pos_dec(c, it)?;
            if asserted_pair(&p.ix.roles, it, a, c) {
                p.assert_moved(c, false)?;
            }
        }
        for &e in edit.gone_sets.iter().flatten() {
            p.neg_dec(e, it)?;
        }
        p.settle_successors(it)?;
        let changed_selfs = p.settle_selfs()?;
        // patch_norm_with already sorted and deduplicated the inclusions. Apply
        // them directly unless a second source changes in this same edit. A stable
        // second source keeps the told rule present in both versions.
        for &(pair, on) in edit.toggles {
            p.ctl.tick(1)?;
            if p.extra.get(&pair).is_none_or(|&d| d == 0) && !p.counts().extra.contains_key(&pair) {
                Patch::push(&mut p.ctl, &mut p.told, (pair.0, pair.1, on))?;
            }
        }
        // Only the changes from other sources need ordering. Combine both changes
        // before deciding whether the pair crossed zero, including a handover from
        // an inclusion to a range or the other way around.
        let mut pairs = Vec::new();
        p.ctl.room(&mut pairs, p.extra.len())?;
        for (&k, &d) in &p.extra {
            p.ctl.tick(1)?;
            if d != 0 {
                pairs.push(k);
            }
        }
        sort_polled_keys(&mut pairs, &mut |n| p.ctl.tick(n))?;
        for pair in pairs {
            p.ctl.tick(1)?;
            let sub_after = pair.0 != pair.1 && has_sub(pair);
            let sub_before = match edit.toggles.binary_search_by_key(&pair, |&(k, _)| k) {
                Ok(i) => !edit.toggles[i].1,
                Err(_) => sub_after,
            };
            let d = p.extra[&pair];
            let was = p.counts().extra.get(&pair).copied().unwrap_or(0);
            let now = i64::from(was) + d;
            if now < 0 {
                return Err(Miss::Underflow);
            }
            let now = u32::try_from(now).map_err(|_| overflow())?;
            if now == 0 {
                p.counts().extra.remove(&pair);
            } else {
                if was == 0 {
                    let Patch { ix, ctl, .. } = &mut p;
                    ctl.room_phys_map(&ix.counts.as_ref().expect("counts").extra)?;
                }
                p.counts().extra.insert(pair, now);
            }
            let (before, after) = (sub_before || was > 0, sub_after || now > 0);
            if before != after {
                Patch::push(&mut p.ctl, &mut p.told, (pair.0, pair.1, after))?;
            }
        }
        let Patch {
            ix,
            mut told,
            mut conj,
            mut exist,
            mut ctl,
            mut changed,
            mut succ_changed,
            ..
        } = p;
        let additive = if emit_additive {
            let mut add_told: Vec<(Ex, Ex)> = Vec::new();
            for &(h, rhs, on) in &told {
                ctl.tick(1)?;
                debug_assert!(on, "additive patch must only add told pairs");
                if on && (h as usize) < old_len {
                    Patch::push(&mut ctl, &mut add_told, (h, rhs))?;
                }
            }
            add_told.sort_unstable();
            add_told.dedup();
            let mut add_conj: Vec<(Ex, Ex, Ex)> = Vec::new();
            for &(a, (b, k), on) in &conj {
                ctl.tick(1)?;
                debug_assert!(on, "additive patch must only add conj rules");
                if on && (a as usize) < old_len && (b as usize) < old_len && a <= b {
                    Patch::push(&mut ctl, &mut add_conj, (a, b, k))?;
                }
            }
            add_conj.sort_unstable();
            add_conj.dedup();
            let mut add_exist: Vec<(Ex, Role, Ex)> = Vec::new();
            for &(f, (r, x), on) in &exist {
                ctl.tick(1)?;
                debug_assert!(on, "additive patch must only add exist rules");
                if on && (f as usize) < old_len {
                    Patch::push(&mut ctl, &mut add_exist, (f, r, x))?;
                }
            }
            add_exist.sort_unstable();
            add_exist.dedup();
            succ_changed.sort_unstable();
            succ_changed.dedup();
            let new_disjoint_from = if edit.new_sets.is_empty() {
                usize::MAX
            } else {
                edit.sets
                    .map_or(usize::MAX, |s| s.len().saturating_sub(edit.new_sets.len()))
            };
            Some(AdditiveDelta {
                told: add_told,
                conj: add_conj,
                exist: add_exist,
                succ_changed,
                new_disjoint_from,
            })
        } else {
            None
        };
        grow_heads(&mut ix.heads, it, &mut ctl)?;
        {
            let len = ix.heads.len();
            let c = ix.counts.as_mut().expect("counts");
            for v in [&mut c.neg, &mut c.pos] {
                ctl.room(v, len.saturating_sub(v.len()))?;
                v.resize(len, 0);
            }
        }
        let c = ix.counts.as_mut().expect("counts");
        let [g_told, g_conj, g_exist] = &mut c.garbage;
        apply_table(
            &mut ix.heads,
            &mut ix.told,
            g_told,
            &mut told,
            |h| &mut h.told,
            true,
            &mut ctl,
            mark,
            &mut changed,
        )?;
        apply_table(
            &mut ix.heads,
            &mut ix.conj,
            g_conj,
            &mut conj,
            |h| &mut h.conj,
            false,
            &mut ctl,
            mark,
            &mut changed,
        )?;
        apply_table(
            &mut ix.heads,
            &mut ix.exist,
            g_exist,
            &mut exist,
            |h| &mut h.exist,
            false,
            &mut ctl,
            mark,
            &mut changed,
        )?;
        if let Some(sets) = edit.sets {
            ix.disjoint = regroup(&mut ix.heads, sets, &mut ctl)?;
            // the members of the sets that came or went read other sets, which a
            // comparison of the indexes finds by their members
            for &e in edit.gone_sets.iter().chain(edit.new_sets).flatten() {
                ctl.tick(1)?;
                if (e as usize) < mark {
                    ctl.room(&mut changed, 1)?;
                    changed.push(e);
                }
            }
        }
        changed.sort_unstable();
        changed.dedup();
        // the individuals that the normalization meets after an edit that names one, as
        // a build reads them from the interner, and those of the index before the patch
        // that it no longer meets
        let mut dead_nominals = Vec::new();
        if edit.nominals {
            #[cfg(test)]
            let _reread = Reread::enter();
            let mut nominals: Vec<Ex> = Vec::new();
            let mut anonymous: Vec<Ex> = Vec::new();
            for (i, &m) in it.met_individuals.iter().enumerate() {
                ctl.tick(1)?;
                if !m {
                    continue;
                }
                let Some(e) = it.get(&Node::Nominal(i as u32)) else {
                    continue;
                };
                Patch::push(&mut ctl, &mut nominals, e)?;
                if super::is_anonymous(&it.individuals[i]) {
                    Patch::push(&mut ctl, &mut anonymous, e)?;
                }
            }
            ctl.tick(nominals.len())?;
            nominals.sort_unstable();
            anonymous.sort_unstable();
            if mark > 0 {
                for &n in &ix.nominals {
                    ctl.tick(1)?;
                    if nominals.binary_search(&n).is_err() {
                        Patch::push(&mut ctl, &mut dead_nominals, n)?;
                    }
                }
            }
            ix.nominals = nominals;
            ix.anonymous = anonymous;
        }
        let nominal_selfs = !ix.selfs.is_empty() && !ix.nominals.is_empty();
        let nominal_selfs_gained = nominal_selfs && !ix.nominal_selfs;
        ix.nominal_selfs = nominal_selfs;
        #[cfg(test)]
        if PATCH_MISS.with(|c| c.replace(false)) {
            return Err(Miss::Underflow);
        }
        // the accounting root that a build takes from the interner
        ix.numeric_ledger = it.ranges.ledger.clone();
        Ok(Patched {
            heads: old_len,
            changed,
            dead_nominals,
            changed_selfs,
            nominal_selfs_gained,
            additive,
        })
    }

    /// The live entries of the told, conjunction and existential arrays, which a build
    /// of the same axioms gives, without what patches left out of use.
    pub(super) fn spilled(&self) -> [usize; 3] {
        self.counts.as_ref().map_or([0; 3], |c| c.garbage)
    }
}

#[cfg(test)]
impl Index {
    /// A copy of an index without rules of another tier, checker components or
    /// top-chain rules, which [`Index::patch`] does not cover.
    pub(in crate::classify) fn test_copy(&self) -> Option<Index> {
        if self.horn.is_some() || self.dl.is_some() || self.dt.is_some() || self.top_chain.is_some()
        {
            return None;
        }
        Some(Index {
            top_chain: None,
            numeric_ledger: self.numeric_ledger.clone(),
            heads: self.heads.clone(),
            told: self.told.clone(),
            conj: self.conj.clone(),
            exist: self.exist.clone(),
            exist_shared: self.exist_shared.clone(),
            disjoint: self.disjoint.clone(),
            selfs: self.selfs.clone(),
            roles: self.roles.clone(),
            vals: self.vals.clone(),
            neg_data: self.neg_data.clone(),
            universal: self.universal.clone(),
            keys: self.keys.clone(),
            nominals: self.nominals.clone(),
            anonymous: self.anonymous.clone(),
            nominal_selfs: self.nominal_selfs,
            tops: self.tops,
            horn: None,
            dl: None,
            dt: None,
            counts: self.counts.clone(),
        })
    }

    /// Asserts that the expressions `list` that a patch of `old` into this index gave,
    /// with the head count `heads` of `old`, hold every expression that
    /// [`Index::changed`] finds between the two, and only those when `exact`.
    pub(in crate::classify) fn assert_changed_covers(
        &self,
        old: &Index,
        heads: usize,
        list: &[Ex],
        exact: bool,
    ) {
        assert_eq!(heads, old.heads.len(), "the head count before the patch");
        assert!(list.is_sorted(), "the list is sorted");
        let marks = self.changed(old, &|| Ok::<(), ()>(())).unwrap();
        let want: Vec<Ex> = (0..marks.len() as Ex)
            .filter(|&e| marks[e as usize])
            .collect();
        for &e in &want {
            assert!(
                list.binary_search(&e).is_ok(),
                "the patch leaves out the changed expression {e}: {:?}",
                old.heads[e as usize].node
            );
        }
        if exact {
            assert_eq!(
                list,
                want.as_slice(),
                "the patch gives only changed expressions"
            );
        }
    }

    /// Asserts that a patched index reads the rules of `b`, an index built over the same
    /// axioms and interner with counts: the same heads, lists and other tables, the same
    /// logical size, and the same counts.
    pub(in crate::classify) fn assert_patch_equivalent(&self, b: &Index) {
        assert_eq!(self.heads.len(), b.heads.len(), "heads");
        for (e, (x, y)) in self.heads.iter().zip(&b.heads).enumerate() {
            assert_eq!(x.node, y.node, "node of {e}");
            assert_eq!(x.succ, y.succ, "successor of {e}");
            assert_eq!(self.told_of(x), b.told_of(y), "told subsumers of {e}");
            assert_eq!(self.conj_of(x), b.conj_of(y), "conjunctions of {e}");
            assert_eq!(self.exist_of(x), b.exist_of(y), "existentials of {e}");
        }
        // the sets of each member, by their members, since a patch keeps the order of
        // the held sets while a build follows the order of the axioms
        let sets = |ix: &Index| {
            let mut sets: Vec<Vec<Ex>> = Vec::new();
            for (e, h) in ix.heads.iter().enumerate() {
                for &s in ix.disjoint_of(h) {
                    if sets.len() <= s as usize {
                        sets.resize(s as usize + 1, Vec::new());
                    }
                    sets[s as usize].push(e as Ex);
                }
            }
            ix.heads
                .iter()
                .map(|h| {
                    let mut of: Vec<Vec<Ex>> = ix
                        .disjoint_of(h)
                        .iter()
                        .map(|&s| sets[s as usize].clone())
                        .collect();
                    of.sort();
                    of
                })
                .collect::<Vec<_>>()
        };
        assert_eq!(sets(self), sets(b), "disjointness sets");
        assert_eq!(self.selfs, b.selfs, "self restrictions");
        assert_eq!(self.universal, b.universal, "universal restrictions");
        assert_eq!(self.nominals, b.nominals, "nominals");
        assert_eq!(self.anonymous, b.anonymous, "anonymous individuals");
        assert_eq!(self.nominal_selfs, b.nominal_selfs);
        assert_eq!(self.tops, b.tops);
        // the tables that a patchable edit leaves as they are, which a kept run
        // that patches the index reads without comparing two indexes (item 1365)
        assert_eq!(self.keys, b.keys, "keys");
        assert_eq!(self.vals, b.vals, "data values");
        assert_eq!(self.neg_data, b.neg_data, "negative data restrictions");
        assert!(self.roles == b.roles, "role tables");
        assert!(self.horn.is_none() && self.dl.is_none() && self.dt.is_none());
        assert_eq!(self.logical_bytes(), b.logical_bytes(), "logical bytes");
        let (x, y) = (
            self.counts.as_deref().expect("patched counts"),
            b.counts.as_deref().expect("built counts"),
        );
        assert_eq!(x.neg, y.neg, "negative counts");
        assert_eq!(x.pos, y.pos, "positive counts");
        assert_eq!(x.extra, y.extra, "other told sources");
        assert_eq!(x.asserted, y.asserted, "asserted restrictions");
        let live = |ix: &Index| {
            [
                ix.told.len() - ix.spilled()[0],
                ix.conj.len() - ix.spilled()[1],
                ix.exist.len() - ix.spilled()[2],
            ]
        };
        assert_eq!(live(self), live(b), "live entries");
    }

    /// The entries of the told array out of use, and its length.
    pub(in crate::classify) fn told_garbage(&self) -> (usize, usize) {
        (self.spilled()[0], self.told.len())
    }
}

#[cfg(test)]
mod span_tests {
    use super::*;

    #[test]
    fn spilled_span_endpoint_checks_u32_overflow() {
        let max = u32::MAX as usize;
        // Exact boundary: start + len == u32::MAX fits.
        assert_eq!(
            checked_span(max - 32, 32).map(|s| (s.start, s.len)),
            Some((u32::MAX - 32, 32))
        );
        // Crossing u32::MAX by 1 (even though start fits in u32) is rejected.
        assert!(checked_span(max - 31, 32).is_none());
        assert!(checked_span(max - 15, 32).is_none());
        // Zero-length span normalizes start to 0 when start fits in u32.
        assert_eq!(checked_span(max, 0).map(|s| (s.start, s.len)), Some((0, 0)));
        // Start above u32::MAX is rejected even for zero length when `usize` is wider
        // than `u32`.
        if let Some(above_max) = max.checked_add(1) {
            assert!(checked_span(above_max, 0).is_none());
        }

        // Ordinary append within capacity and u32 endpoint.
        assert_eq!(spill_plan(max - 32, max, 0, 32), SpillPlan::Append);
        // Fully live table at u32::MAX - 15 spilling 32 entries cannot fit even with spare
        // capacity or after compaction; must fall back to full rebuild.
        assert_eq!(
            spill_plan(max - 15, max.saturating_add(100), 0, 32),
            SpillPlan::Rebuild
        );
        // Same physical length with enough garbage so `live + new <= u32::MAX` compacts
        // via relayout instead of wrapping or rebuilding.
        assert_eq!(
            spill_plan(max - 15, max.saturating_add(100), 64, 32),
            SpillPlan::Relayout
        );
        // One past the exact endpoint with no garbage must rebuild.
        assert_eq!(
            spill_plan(max - 31, max.saturating_add(1), 0, 32),
            SpillPlan::Rebuild
        );
        // `usize::MAX` addition overflow must never wrap into `Append`.
        assert_eq!(
            spill_plan(usize::MAX - 4, usize::MAX, 0, 8),
            SpillPlan::Rebuild
        );
    }
}
