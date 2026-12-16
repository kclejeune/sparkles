//! Differential additive EL+ saturation.
//!
//! When an already-converged pure OWL 2 EL+ [`super::Saturation`] receives a purely
//! additive edit (`removed.is_empty()`), EL+ monotonicity guarantees that every conclusion
//! already stored in `self.ctx` remains valid. Instead of clearing affected contexts and
//! re-saturating them from scratch, this module computes the exact monotone rule delta
//! (either directly from an in-place [`super::index::Index::patch`] or by diffing `old_ix`
//! against `new_ix` when role axioms, role chains, ranges, or `HasKey` axioms were added),
//! pre-admits all scratch and context growth against `limits`, and seeds only the affected
//! existing contexts onto the saturation worklist.

use super::dl_clause::{checked_hash_table_bytes, hash_table_grow_bound};
use super::index::{AdditiveDelta, CompIndex, CompScratch, Ex, Index, Node, Role, Roles};
use super::retained_norm::vec_growth;
use super::saturate::{self, Concl, Ctx};
use super::{Error, Limits, Marks, POLL_INVALIDATE, cover_memory, poll};
use rustc_hash::FxHashMap;
use std::sync::OnceLock;
use std::sync::atomic::AtomicU64;

/// Factored role-composition diff over joint `(old, new)` role signatures, preserving exact
/// `keeps_composed` seeding without enumerating concrete `(r1, r2)` pairs or retaining `old_ix`.
#[derive(Default)]
pub(super) struct CompDiff {
    /// For each pre-existing role `r < old_roles`, its joint left signature ID.
    left_sig: Vec<u32>,
    /// For each pre-existing role `r < old_roles`, its joint right signature ID.
    right_sig: Vec<u32>,
    /// For each joint signature pair `(jl, jr)` with additions or newly-forwardable targets:
    /// `(target, was_in_old)`.
    pairs: FxHashMap<(u32, u32), Vec<(Role, bool)>>,
    /// Old role flags and equivalence-class representatives, populated only when at least one
    /// `(t, true)` entry exists so `old_keeps_composed(r1, r2, t)` is evaluated exactly.
    old_keeps_forward: Vec<bool>,
    old_linear: Vec<bool>,
    old_equiv_rep: Vec<Role>,
}

impl CompDiff {
    #[inline]
    pub(super) fn is_empty(&self) -> bool {
        self.pairs.is_empty()
    }

    fn bytes(&self) -> usize {
        let pairs_inner: usize = self
            .pairs
            .values()
            .map(|v| {
                v.capacity()
                    .saturating_mul(std::mem::size_of::<(Role, bool)>())
            })
            .sum();
        self.left_sig
            .capacity()
            .saturating_mul(std::mem::size_of::<u32>())
            .saturating_add(
                self.right_sig
                    .capacity()
                    .saturating_mul(std::mem::size_of::<u32>()),
            )
            .saturating_add(
                checked_hash_table_bytes(
                    self.pairs.capacity(),
                    std::mem::size_of::<((u32, u32), Vec<(Role, bool)>)>(),
                )
                .unwrap_or(usize::MAX),
            )
            .saturating_add(pairs_inner)
            .saturating_add(self.old_keeps_forward.capacity())
            .saturating_add(self.old_linear.capacity())
            .saturating_add(
                self.old_equiv_rep
                    .capacity()
                    .saturating_mul(std::mem::size_of::<Role>()),
            )
    }

    #[inline]
    fn old_keeps_composed(&self, r1: Role, r2: Role, t: Role) -> bool {
        self.old_keeps_forward
            .get(t as usize)
            .copied()
            .unwrap_or(false)
            && !(self.old_linear.get(t as usize).copied().unwrap_or(false)
                && self.old_equiv_rep.get(r1 as usize) == self.old_equiv_rep.get(t as usize)
                && self.old_equiv_rep.get(r2 as usize) == self.old_equiv_rep.get(t as usize))
    }

    /// Invokes `f(t, new_fwd)` for every target `t` of `(r1, r2)` that is newly composed or
    /// newly forward-kept under `new_roles`.
    fn for_pair<E>(
        &self,
        r1: Role,
        r2: Role,
        new_roles: &Roles,
        mut f: impl FnMut(Role, bool) -> Result<(), E>,
    ) -> Result<(), E> {
        let (Some(&jl), Some(&jr)) = (
            self.left_sig.get(r1 as usize),
            self.right_sig.get(r2 as usize),
        ) else {
            return Ok(());
        };
        let Some(entries) = self.pairs.get(&(jl, jr)) else {
            return Ok(());
        };
        for &(t, was_in) in entries {
            let new_fwd = new_roles.keeps_composed(r1, r2, t);
            if !was_in || (new_fwd && !self.old_keeps_composed(r1, r2, t)) {
                f(t, new_fwd)?;
            }
        }
        Ok(())
    }
}

/// Complete monotone rule delta between a previously converged EL+ index and the updated
/// EL+ index on a purely additive edit.
pub(super) struct MonotoneDiff {
    /// Head count of the previous index (`self.ctx[..old_heads]` may hold pre-existing contexts).
    pub old_heads: usize,
    /// Newly added told subsumptions `(lhs, rhs)` with `lhs < old_heads`.
    pub told: Vec<(Ex, Ex)>,
    /// Newly added negative conjunction rules `(a, b, conj_ex)` with `a < old_heads && b < old_heads`.
    pub conj: Vec<(Ex, Ex, Ex)>,
    /// Newly added negative existential rules `(filler, role, exist_ex)` with `filler < old_heads`.
    pub exist: Vec<(Ex, Role, Ex)>,
    /// Existing `Node::Exist(role, _)` expressions (`e < old_heads`) whose `succ` changed to `new_succ`.
    pub succ_changed: Vec<(Ex, Role, Ex)>,
    /// Newly added negative `ObjectHasSelf` rules `(role, exist_ex)`.
    pub new_selfs: Vec<(Role, Ex)>,
    /// Newly added reflexive roles.
    pub new_reflexive: Vec<Role>,
    /// Starting index of newly appended disjointness sets (`usize::MAX` if none).
    pub new_disjoint_from: usize,
    /// Whether `ix.roles` changed compared to the previous index.
    pub roles_changed: bool,
    /// For each pre-existing role `r < old_roles`, newly gained superroles (`new.sup[r] \ old.sup[r]`).
    pub new_sups: Vec<Vec<Role>>,
    /// For each pre-existing role `r < old_roles`, whether `r` newly needs forward links
    /// (`keeps_forward` flipped `false -> true`, or `linear` flipped `true -> false` while
    /// `keeps_forward` is `true`).
    pub new_fwd_roles: Vec<bool>,
    /// For each pre-existing role `r < old_roles`, its new range if `range[r]` changed.
    pub range_grew: Vec<Option<Ex>>,
    /// Newly added or newly forward-kept role compositions for pre-existing roles,
    /// factored by joint old/new left & right signatures.
    pub comp_diff: CompDiff,
    /// Existing expressions `< old_heads` whose rules changed (used to filter cached worlds).
    pub changed_exprs: Vec<Ex>,
}

impl MonotoneDiff {
    /// Builds a [`MonotoneDiff`] from an in-place [`Index::patch`] [`AdditiveDelta`]
    /// where the role hierarchy and `selfs` table are unchanged.
    pub(super) fn from_additive_delta(
        old_heads: usize,
        delta: AdditiveDelta,
        changed_exprs: Vec<Ex>,
    ) -> Self {
        Self {
            old_heads,
            told: delta.told,
            conj: delta.conj,
            exist: delta.exist,
            succ_changed: delta.succ_changed,
            new_selfs: Vec::new(),
            new_reflexive: Vec::new(),
            new_disjoint_from: delta.new_disjoint_from,
            roles_changed: false,
            new_sups: Vec::new(),
            new_fwd_roles: Vec::new(),
            range_grew: Vec::new(),
            comp_diff: CompDiff::default(),
            changed_exprs,
        }
    }

    /// Approximate physical heap bytes currently held by this diff structure.
    #[allow(dead_code)]
    pub(super) fn bytes(&self) -> usize {
        let new_sups_inner: usize = self
            .new_sups
            .iter()
            .map(|v| v.capacity().saturating_mul(std::mem::size_of::<Role>()))
            .sum();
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
            .saturating_add(
                self.new_selfs
                    .capacity()
                    .saturating_mul(std::mem::size_of::<(Role, Ex)>()),
            )
            .saturating_add(
                self.new_reflexive
                    .capacity()
                    .saturating_mul(std::mem::size_of::<Role>()),
            )
            .saturating_add(
                self.new_sups
                    .capacity()
                    .saturating_mul(std::mem::size_of::<Vec<Role>>()),
            )
            .saturating_add(new_sups_inner)
            .saturating_add(self.new_fwd_roles.capacity())
            .saturating_add(
                self.range_grew
                    .capacity()
                    .saturating_mul(std::mem::size_of::<Option<Ex>>()),
            )
            .saturating_add(self.comp_diff.bytes())
            .saturating_add(
                self.changed_exprs
                    .capacity()
                    .saturating_mul(std::mem::size_of::<Ex>()),
            )
    }

    /// Whether any rule in this diff can affect pre-existing initialized contexts.
    pub(super) fn needs_context_scan(&self, disjoint_len: usize) -> bool {
        !self.told.is_empty()
            || !self.conj.is_empty()
            || !self.exist.is_empty()
            || !self.succ_changed.is_empty()
            || !self.new_selfs.is_empty()
            || !self.new_reflexive.is_empty()
            || self.new_disjoint_from < disjoint_len
            || self.roles_changed
    }
}

/// Memory admission tracker for differential additive EL+ diffing and seeding.
///
/// Tracks `live_base + scratch` against `limits.max_memory` and `limits.charge`, updating
/// `peak` strictly on accepted allocations (never leaking refused requests).
pub(super) struct DiffBudget<'a> {
    limits: &'a Limits,
    live_base: usize,
    scratch: usize,
    peak: usize,
    paid: usize,
}

impl<'a> DiffBudget<'a> {
    pub(super) fn new(limits: &'a Limits, live_base: usize, peak: usize) -> Self {
        let paid = if limits.charge.is_some() { peak } else { 0 };
        Self {
            limits,
            live_base,
            scratch: 0,
            peak,
            paid,
        }
    }

    pub(super) fn peak(&self) -> usize {
        self.peak
    }

    pub(super) fn release_base(&mut self, bytes: usize) {
        self.live_base = self.live_base.saturating_sub(bytes);
    }

    pub(super) fn check_peak(&mut self, extra_overlap: usize) -> Result<(), Error> {
        let Some(used) = self
            .live_base
            .checked_add(self.scratch)
            .and_then(|n| n.checked_add(extra_overlap))
        else {
            return Err(Error::Memory {
                limit: self.limits.max_memory.unwrap_or(usize::MAX),
                used: usize::MAX,
            });
        };
        let charge = self
            .limits
            .charge
            .as_deref()
            .map(|f| f as &(dyn Fn(usize) -> bool + Sync));
        if self.limits.max_memory.is_some_and(|m| used > m)
            || (charge.is_some()
                && !cover_memory(used, self.limits.max_memory, charge, &mut self.paid))
        {
            return Err(Error::Memory {
                limit: self.limits.max_memory.unwrap_or(used),
                used,
            });
        }
        self.peak = self.peak.max(used);
        Ok(())
    }

    pub(super) fn add_scratch(&mut self, bytes: usize) -> Result<(), Error> {
        let Some(next) = self.scratch.checked_add(bytes) else {
            return Err(Error::Memory {
                limit: self.limits.max_memory.unwrap_or(usize::MAX),
                used: usize::MAX,
            });
        };
        self.check_peak(bytes)?;
        self.scratch = next;
        Ok(())
    }

    pub(super) fn free_scratch(&mut self, bytes: usize) {
        self.scratch = self.scratch.saturating_sub(bytes);
    }

    pub(super) fn push_vec<T>(&mut self, v: &mut Vec<T>, item: T) -> Result<(), Error> {
        if v.len() == v.capacity() {
            let elem = std::mem::size_of::<T>();
            let old_bytes = v.capacity().saturating_mul(elem);
            let grow = vec_growth(v.len(), v.capacity(), 1, elem);
            self.check_peak(grow)?;
            v.reserve(1);
            let new_bytes = v.capacity().saturating_mul(elem);
            self.scratch = self
                .scratch
                .saturating_sub(old_bytes)
                .saturating_add(new_bytes);
        }
        v.push(item);
        Ok(())
    }

    pub(super) fn reserve_vec<T>(&mut self, v: &mut Vec<T>, add: usize) -> Result<(), Error> {
        if v.len().saturating_add(add) <= v.capacity() {
            return Ok(());
        }
        let elem = std::mem::size_of::<T>();
        let old_bytes = v.capacity().saturating_mul(elem);
        let grow = vec_growth(v.len(), v.capacity(), add, elem);
        self.check_peak(grow)?;
        v.reserve(add);
        let new_bytes = v.capacity().saturating_mul(elem);
        self.scratch = self
            .scratch
            .saturating_sub(old_bytes)
            .saturating_add(new_bytes);
        Ok(())
    }
}

/// Checks sorted slice `old` is a subset of sorted slice `new`, pushing every element of
/// `new \ old` into `out` via `on_new`. Returns `Ok(false)` if any element of `old` is
/// missing from `new` (non-monotone change -> caller falls back cleanly).
pub(super) fn diff_sorted_subset<T: Copy + Ord>(
    old: &[T],
    new: &[T],
    mut on_new: impl FnMut(T) -> Result<(), Error>,
    tick: &mut impl FnMut(usize) -> Result<(), Error>,
) -> Result<bool, Error> {
    let (mut i, mut j) = (0usize, 0usize);
    while i < old.len() && j < new.len() {
        tick(1)?;
        match old[i].cmp(&new[j]) {
            std::cmp::Ordering::Equal => {
                i += 1;
                j += 1;
            }
            std::cmp::Ordering::Greater => {
                on_new(new[j])?;
                j += 1;
            }
            std::cmp::Ordering::Less => return Ok(false),
        }
    }
    if i < old.len() {
        return Ok(false);
    }
    while j < new.len() {
        tick(1)?;
        on_new(new[j])?;
        j += 1;
    }
    Ok(true)
}

/// Computes the exact [`MonotoneDiff`] from `old` to `new` on a purely additive EL+ edit.
/// Returns `Ok(None)` if any structural invariant is non-monotone or outside the supported
/// pure EL+ fragment, signalling a clean fallback to full re-classification.
pub(super) fn diff_indices(
    old: &Index,
    new: &Index,
    old_disjoint_len: usize,
    new_disjoint_len: usize,
    need_changed_exprs: bool,
    limits: &Limits,
    budget: &mut DiffBudget<'_>,
) -> Result<Option<MonotoneDiff>, Error> {
    if !old.additive_el_compatible()
        || !new.additive_el_compatible()
        || old.nominal_selfs != new.nominal_selfs
        || new.head_len() < old.head_len()
        || new_disjoint_len < old_disjoint_len
        || new.roles.sup.len() < old.roles.sup.len()
    {
        return Ok(None);
    }
    let old_heads = old.head_len();
    let old_roles = old.roles.sup.len();
    let mut since_poll = 0usize;
    let mut tick = |work: usize| -> Result<(), Error> {
        since_poll = since_poll.saturating_add(work);
        if since_poll >= POLL_INVALIDATE {
            #[cfg(test)]
            super::retained_norm::EL_INVALIDATE_POLLS.with(|c| c.set(c.get() + 1));
            poll(limits)?;
            since_poll = 0;
        }
        Ok(())
    };

    let mut told: Vec<(Ex, Ex)> = Vec::new();
    let mut conj: Vec<(Ex, Ex, Ex)> = Vec::new();
    let mut exist: Vec<(Ex, Role, Ex)> = Vec::new();
    let mut succ_changed: Vec<(Ex, Role, Ex)> = Vec::new();
    let mut changed_exprs: Vec<Ex> = Vec::new();

    for e in 0..old_heads as Ex {
        tick(1)?;
        let oh = old.head(e);
        let nh = new.head(e);
        if oh.node != nh.node {
            return Ok(None);
        }
        let mut head_changed = false;
        if oh.succ != nh.succ {
            if let Node::Exist(r, _) = nh.node {
                budget.push_vec(&mut succ_changed, (e, r, nh.succ))?;
                head_changed = true;
            } else {
                return Ok(None);
            }
        }
        let ot = old.told_of(oh);
        let nt = new.told_of(nh);
        if ot != nt {
            let ok = diff_sorted_subset(
                ot,
                nt,
                |rhs| {
                    head_changed = true;
                    budget.push_vec(&mut told, (e, rhs))
                },
                &mut tick,
            )?;
            if !ok {
                return Ok(None);
            }
        }
        let oc = old.conj_of(oh);
        let nc = new.conj_of(nh);
        if oc != nc {
            let ok = diff_sorted_subset(
                oc,
                nc,
                |(partner, k)| {
                    head_changed = true;
                    if (partner as usize) < old_heads && e <= partner {
                        budget.push_vec(&mut conj, (e, partner, k))?;
                    }
                    Ok(())
                },
                &mut tick,
            )?;
            if !ok {
                return Ok(None);
            }
        }
        let oe = old.exist_of(oh);
        let ne = new.exist_of(nh);
        if oe != ne {
            let ok = diff_sorted_subset(
                oe,
                ne,
                |(r, x)| {
                    head_changed = true;
                    budget.push_vec(&mut exist, (e, r, x))
                },
                &mut tick,
            )?;
            if !ok {
                return Ok(None);
            }
        }
        let od = old.disjoint_of(oh);
        let nd = new.disjoint_of(nh);
        if od != nd {
            let ok = diff_sorted_subset(
                od,
                nd,
                |_| {
                    head_changed = true;
                    Ok(())
                },
                &mut tick,
            )?;
            if !ok {
                return Ok(None);
            }
        }
        if head_changed && need_changed_exprs {
            budget.push_vec(&mut changed_exprs, e)?;
        }
    }

    let mut new_selfs: Vec<(Role, Ex)> = Vec::new();
    if old.selfs != new.selfs {
        let ok = diff_sorted_subset(
            &old.selfs,
            &new.selfs,
            |pair| budget.push_vec(&mut new_selfs, pair),
            &mut tick,
        )?;
        if !ok {
            return Ok(None);
        }
    }

    let mut new_reflexive: Vec<Role> = Vec::new();
    let mut new_sups: Vec<Vec<Role>> = Vec::new();
    let mut new_fwd_roles: Vec<bool> = Vec::new();
    let mut range_grew: Vec<Option<Ex>> = Vec::new();
    let mut comp_diff = CompDiff::default();
    let roles_changed = old.roles != new.roles;

    if roles_changed {
        // Reflexive roles: sorted slices, check monotone growth.
        for &r in &old.roles.reflexive {
            tick(1)?;
            if !new.roles.reflexive.contains(&r) {
                return Ok(None);
            }
        }
        for &r in &new.roles.reflexive {
            tick(1)?;
            if !old.roles.reflexive.contains(&r) {
                budget.push_vec(&mut new_reflexive, r)?;
            }
        }
        // Per-role hierarchy, forward-link flags, and ranges for pre-existing roles.
        budget.add_scratch(
            old_roles
                .saturating_mul(std::mem::size_of::<Vec<Role>>())
                .saturating_add(old_roles)
                .saturating_add(old_roles.saturating_mul(std::mem::size_of::<Option<Ex>>())),
        )?;
        new_sups = vec![Vec::new(); old_roles];
        new_fwd_roles = vec![false; old_roles];
        range_grew = vec![None; old_roles];

        for r in 0..old_roles {
            tick(1)?;
            let os = &old.roles.sup[r];
            let ns = &new.roles.sup[r];
            if os != ns {
                let ok = diff_sorted_subset(
                    os,
                    ns,
                    |sup| budget.push_vec(&mut new_sups[r], sup),
                    &mut tick,
                )?;
                if !ok {
                    return Ok(None);
                }
            }
            let r_id = r as Role;
            let new_fwd = new.roles.keeps_forward(r_id);
            let old_fwd = old.roles.keeps_forward(r_id);
            if old_fwd && !new_fwd {
                return Ok(None);
            }
            let lost_linear = old.roles.linear.get(r).copied().unwrap_or(false)
                && !new.roles.linear.get(r).copied().unwrap_or(false);
            if new_fwd && (!old_fwd || lost_linear) {
                new_fwd_roles[r] = true;
            }
            let orng = old.roles.range.get(r).copied().flatten();
            let nrng = new.roles.range.get(r).copied().flatten();
            if orng != nrng {
                match nrng {
                    Some(c) => range_grew[r] = Some(c),
                    None => return Ok(None),
                }
            }
        }

        // Verify no old composition disappeared, and record newly added / newly forward-kept ones
        // by grouping old role IDs by joint `(old, new)` left & right signatures.
        // Skip the composition diff altogether when declared rows, pre-existing superrole
        // closures, and forward-link/linear flags are all unchanged (e.g. range-only edits).
        let any_sup_grew = new_sups.iter().any(|v| !v.is_empty());
        let any_fwd_recheck = new_fwd_roles.iter().any(|&b| b);
        let mut same_decl = old.roles.comp.rows().len() == new.roles.comp.rows().len();
        if same_decl {
            for (ra, rb) in old.roles.comp.rows().iter().zip(new.roles.comp.rows()) {
                tick(1)?;
                if ra.left != rb.left || ra.right != rb.right || ra.targets != rb.targets {
                    same_decl = false;
                    break;
                }
            }
        }
        if !(old.roles.comp.is_empty() && new.roles.comp.is_empty())
            && !(same_decl && !any_sup_grew && !any_fwd_recheck)
        {
            let sig_map_bytes = old_roles.saturating_mul(2 * std::mem::size_of::<u32>());
            budget.add_scratch(sig_map_bytes)?;
            let mut left_sig_map: Vec<u32> = Vec::with_capacity(old_roles);
            let mut right_sig_map: Vec<u32> = Vec::with_capacity(old_roles);
            let mut joint_left: Vec<(u32, u32)> = Vec::new();
            let mut joint_right: Vec<(u32, u32)> = Vec::new();
            let mut left_intern: FxHashMap<(u32, u32), u32> = FxHashMap::default();
            let mut right_intern: FxHashMap<(u32, u32), u32> = FxHashMap::default();
            let mut temp_bytes = 0usize;

            for r in 0..old_roles as Role {
                tick(1)?;
                let lp = (old.roles.comp.left_sig_of(r), new.roles.comp.left_sig_of(r));
                let jl = if let Some(&id) = left_intern.get(&lp) {
                    id
                } else {
                    let id = joint_left.len() as u32;
                    let map_grow = hash_table_grow_bound(
                        left_intern.len(),
                        left_intern.capacity(),
                        1,
                        std::mem::size_of::<((u32, u32), u32)>(),
                    )
                    .unwrap_or(usize::MAX);
                    let vec_grow = vec_growth(
                        joint_left.len(),
                        joint_left.capacity(),
                        1,
                        std::mem::size_of::<(u32, u32)>(),
                    );
                    let add = map_grow.saturating_add(vec_grow);
                    budget.add_scratch(add)?;
                    temp_bytes = temp_bytes.saturating_add(add);
                    joint_left.push(lp);
                    left_intern.insert(lp, id);
                    id
                };
                left_sig_map.push(jl);

                let rp = (
                    old.roles.comp.right_sig_of(r),
                    new.roles.comp.right_sig_of(r),
                );
                let jr = if let Some(&id) = right_intern.get(&rp) {
                    id
                } else {
                    let id = joint_right.len() as u32;
                    let map_grow = hash_table_grow_bound(
                        right_intern.len(),
                        right_intern.capacity(),
                        1,
                        std::mem::size_of::<((u32, u32), u32)>(),
                    )
                    .unwrap_or(usize::MAX);
                    let vec_grow = vec_growth(
                        joint_right.len(),
                        joint_right.capacity(),
                        1,
                        std::mem::size_of::<(u32, u32)>(),
                    );
                    let add = map_grow.saturating_add(vec_grow);
                    budget.add_scratch(add)?;
                    temp_bytes = temp_bytes.saturating_add(add);
                    joint_right.push(rp);
                    right_intern.insert(rp, id);
                    id
                };
                right_sig_map.push(jr);
            }
            drop((left_intern, right_intern));

            let mut old_scratch = CompScratch::default();
            let mut new_scratch = CompScratch::default();
            let mut any_recheck = false;
            let mem_limit = budget.limits.max_memory.unwrap_or(usize::MAX);
            let state = std::cell::RefCell::new((&mut *budget, &mut tick, &mut temp_bytes));
            let monotone = CompIndex::for_each_sparse_joint_pair(
                &old.roles.comp,
                &new.roles.comp,
                &joint_left,
                &joint_right,
                &mut |bytes, grow| {
                    let mut st = state.borrow_mut();
                    if grow {
                        st.0.add_scratch(bytes)?;
                        *st.2 = st.2.saturating_add(bytes);
                    } else {
                        let rel = bytes.min(*st.2);
                        *st.2 -= rel;
                        st.0.free_scratch(rel);
                    }
                    Ok(())
                },
                &mut |w| {
                    let mut st = state.borrow_mut();
                    (st.1)(w)
                },
                &mut || Error::Memory {
                    limit: mem_limit,
                    used: usize::MAX,
                },
                |jl, jr| {
                    let (old_ls, new_ls) = joint_left[jl];
                    let (old_rs, new_rs) = joint_right[jr];
                    let old_ts = old.roles.comp_by_sig_fallible(
                        old_ls,
                        old_rs,
                        &mut old_scratch,
                        |bytes, grow| {
                            let mut st = state.borrow_mut();
                            if grow {
                                st.0.add_scratch(bytes)?;
                                *st.2 = st.2.saturating_add(bytes);
                            } else {
                                let rel = bytes.min(*st.2);
                                *st.2 -= rel;
                                st.0.free_scratch(rel);
                            }
                            Ok(())
                        },
                        |w| {
                            let mut st = state.borrow_mut();
                            (st.1)(w)
                        },
                    )?;
                    let new_ts = new.roles.comp_by_sig_fallible(
                        new_ls,
                        new_rs,
                        &mut new_scratch,
                        |bytes, grow| {
                            let mut st = state.borrow_mut();
                            if grow {
                                st.0.add_scratch(bytes)?;
                                *st.2 = st.2.saturating_add(bytes);
                            } else {
                                let rel = bytes.min(*st.2);
                                *st.2 -= rel;
                                st.0.free_scratch(rel);
                            }
                            Ok(())
                        },
                        |w| {
                            let mut st = state.borrow_mut();
                            (st.1)(w)
                        },
                    )?;
                    // Monotonicity: no old minimal target may disappear.
                    for &t in old_ts {
                        {
                            let mut st = state.borrow_mut();
                            (st.1)(1)?;
                        }
                        if new_ts.binary_search(&t).is_err() {
                            return Ok(false);
                        }
                    }
                    let mut entries: Vec<(Role, bool)> = Vec::new();
                    for &t in new_ts {
                        {
                            let mut st = state.borrow_mut();
                            (st.1)(1)?;
                        }
                        let was_in = old_ts.binary_search(&t).is_ok();
                        if !was_in {
                            state.borrow_mut().0.push_vec(&mut entries, (t, false))?;
                        } else if (t as usize) < old_roles
                            && new.roles.keeps_forward(t)
                            && (!old.roles.keeps_forward(t)
                                || (old.roles.linear.get(t as usize).copied().unwrap_or(false)
                                    && !new.roles.linear.get(t as usize).copied().unwrap_or(false)))
                        {
                            any_recheck = true;
                            state.borrow_mut().0.push_vec(&mut entries, (t, true))?;
                        }
                    }
                    if !entries.is_empty() {
                        let key = (jl as u32, jr as u32);
                        let map_grow = hash_table_grow_bound(
                            comp_diff.pairs.len(),
                            comp_diff.pairs.capacity(),
                            1,
                            std::mem::size_of::<((u32, u32), Vec<(Role, bool)>)>(),
                        )
                        .unwrap_or(usize::MAX);
                        state.borrow_mut().0.add_scratch(map_grow)?;
                        comp_diff.pairs.insert(key, entries);
                    }
                    Ok(true)
                },
            )?;
            drop((joint_left, joint_right, old_scratch, new_scratch));
            budget.free_scratch(temp_bytes);
            if !monotone {
                return Ok(None);
            }

            if comp_diff.pairs.is_empty() {
                drop((left_sig_map, right_sig_map));
                budget.free_scratch(sig_map_bytes);
            } else {
                comp_diff.left_sig = left_sig_map;
                comp_diff.right_sig = right_sig_map;
                if any_recheck {
                    let meta_bytes = old_roles.saturating_mul(2 + std::mem::size_of::<Role>());
                    budget.add_scratch(meta_bytes)?;
                    comp_diff.old_keeps_forward = old.roles.right[..old_roles].to_vec();
                    comp_diff.old_linear = (0..old_roles)
                        .map(|r| old.roles.linear.get(r).copied().unwrap_or(false))
                        .collect();
                    let mut equiv_rep = Vec::with_capacity(old_roles);
                    for r in 0..old_roles as Role {
                        tick(1)?;
                        let rep = old.roles.sup[r as usize]
                            .iter()
                            .copied()
                            .find(|&s| old.roles.sub(s, r))
                            .unwrap_or(r);
                        equiv_rep.push(rep);
                    }
                    comp_diff.old_equiv_rep = equiv_rep;
                }
            }
        }
    }

    let new_disjoint_from = if new_disjoint_len > old_disjoint_len {
        old_disjoint_len
    } else {
        usize::MAX
    };

    Ok(Some(MonotoneDiff {
        old_heads,
        told,
        conj,
        exist,
        succ_changed,
        new_selfs,
        new_reflexive,
        new_disjoint_from,
        roles_changed,
        new_sups,
        new_fwd_roles,
        range_grew,
        comp_diff,
        changed_exprs,
    }))
}

#[cfg(test)]
thread_local! {
    /// Whether the seeding scan is expanding a new existential rule over the
    /// predecessors of its filler, so that a test can cancel at a poll inside that loop.
    pub(super) static IN_FAN_IN_SCAN: std::cell::Cell<bool> =
        const { std::cell::Cell::new(false) };
}

/// Marks the predecessor expansion of a new existential rule for [`IN_FAN_IN_SCAN`]
/// until it drops.
#[cfg(test)]
struct FanInScan;

#[cfg(test)]
impl FanInScan {
    fn enter() -> Self {
        IN_FAN_IN_SCAN.with(|c| c.set(true));
        Self
    }
}

#[cfg(test)]
impl Drop for FanInScan {
    fn drop(&mut self) {
        IN_FAN_IN_SCAN.with(|c| c.set(false));
    }
}

/// Output of [`seed_monotone_diff`]: unique target contexts seeded and total queued
/// conclusions pushed into their to-do lists.
pub(super) struct SeedOutcome {
    pub seeds: Vec<Ex>,
    pub seed_count: usize,
}

/// Returns the subslice of `(key, ..)` sorted by first element matching `key`.
#[inline]
fn range_by_first<T>(slice: &[T], key: Ex, first: impl Fn(&T) -> Ex) -> &[T] {
    let start = slice.partition_point(|x| first(x) < key);
    if start >= slice.len() || first(&slice[start]) != key {
        return &[];
    }
    let mut end = start + 1;
    while end < slice.len() && first(&slice[end]) == key {
        end += 1;
    }
    &slice[start..end]
}

/// Seeds existing initialized EL+ contexts in `ctx` with the exact conclusions implied by
/// `diff` without clearing any context. All scratch, context allocations, `props`/`disj`
/// growth, and `todo` queue growth are pre-admitted on `budget` before mutating `ctx`.
#[allow(clippy::too_many_arguments)]
pub(super) fn seed_monotone_diff(
    ctx: &mut [OnceLock<Box<Ctx>>],
    ix: &Index,
    disjoint: &[Vec<Ex>],
    diff: &MonotoneDiff,
    modified_atomics: &mut [AtomicU64],
    limits: &Limits,
    budget: &mut DiffBudget<'_>,
) -> Result<SeedOutcome, Error> {
    if !diff.needs_context_scan(disjoint.len()) {
        return Ok(SeedOutcome {
            seeds: Vec::new(),
            seed_count: 0,
        });
    }

    let old_heads = diff.old_heads.min(ctx.len());
    let is_plain = saturate::plain(ix);
    let mut since_poll = 0usize;
    let mut tick = |work: usize| -> Result<(), Error> {
        since_poll = since_poll.saturating_add(work);
        if since_poll >= POLL_INVALIDATE {
            #[cfg(test)]
            super::retained_norm::EL_INVALIDATE_POLLS.with(|c| c.set(c.get() + 1));
            poll(limits)?;
            since_poll = 0;
        }
        Ok(())
    };

    // Build watched-expression bitset + sorted `few` list for fast `Subs::meets` filtering.
    let has_sub_rules = !diff.told.is_empty()
        || !diff.conj.is_empty()
        || !diff.exist.is_empty()
        || !diff.succ_changed.is_empty()
        || diff.new_disjoint_from < disjoint.len();

    let bits_bytes = if has_sub_rules {
        old_heads.div_ceil(64).saturating_mul(8)
    } else {
        0
    };
    if bits_bytes > 0 {
        budget.add_scratch(bits_bytes)?;
    }
    let mut watched = if has_sub_rules {
        Marks::new(old_heads)
    } else {
        Marks::new(0)
    };
    let mut few: Vec<Ex> = Vec::new();
    let mut mark_watched =
        |e: Ex, few: &mut Vec<Ex>, budget: &mut DiffBudget<'_>| -> Result<(), Error> {
            if (e as usize) < old_heads && watched.insert(e) {
                budget.push_vec(few, e)?;
            }
            Ok(())
        };

    // Build sorted rule views so lookup by watched expression is O(log |edit|).
    let mut told_sorted: Vec<(Ex, Ex)> = Vec::new();
    if !diff.told.is_empty() {
        budget.reserve_vec(&mut told_sorted, diff.told.len())?;
        for &(lhs, rhs) in &diff.told {
            tick(1)?;
            mark_watched(lhs, &mut few, budget)?;
            told_sorted.push((lhs, rhs));
        }
        told_sorted.sort_unstable();
        told_sorted.dedup();
    }

    let mut conj_sorted: Vec<(Ex, Ex, Ex)> = Vec::new();
    if !diff.conj.is_empty() {
        budget.reserve_vec(&mut conj_sorted, diff.conj.len())?;
        for &(a, b, k) in &diff.conj {
            tick(1)?;
            mark_watched(a, &mut few, budget)?;
            conj_sorted.push((a, b, k));
        }
        conj_sorted.sort_unstable();
        conj_sorted.dedup();
    }

    let mut exist_sorted: Vec<(Ex, Role, Ex)> = Vec::new();
    if !diff.exist.is_empty() {
        budget.reserve_vec(&mut exist_sorted, diff.exist.len())?;
        for &(f, s, x) in &diff.exist {
            tick(1)?;
            mark_watched(f, &mut few, budget)?;
            exist_sorted.push((f, s, x));
        }
        exist_sorted.sort_unstable();
        exist_sorted.dedup();
    }

    let mut succ_sorted: Vec<(Ex, Role, Ex)> = Vec::new();
    if !diff.succ_changed.is_empty() {
        budget.reserve_vec(&mut succ_sorted, diff.succ_changed.len())?;
        for &(e, r, new_succ) in &diff.succ_changed {
            tick(1)?;
            mark_watched(e, &mut few, budget)?;
            succ_sorted.push((e, r, new_succ));
        }
        succ_sorted.sort_unstable();
        succ_sorted.dedup();
    }

    let mut disj_by_member: Vec<(Ex, u32)> = Vec::new();
    if diff.new_disjoint_from < disjoint.len() {
        for (set_id, set) in disjoint.iter().enumerate().skip(diff.new_disjoint_from) {
            tick(1)?;
            for &m in set {
                tick(1)?;
                if (m as usize) < old_heads {
                    mark_watched(m, &mut few, budget)?;
                    budget.push_vec(&mut disj_by_member, (m, set_id as u32))?;
                }
            }
        }
        disj_by_member.sort_unstable();
        disj_by_member.dedup();
    }

    let any_sup_grew = diff.new_sups.iter().any(|v| !v.is_empty());
    let any_fwd_role = diff.new_fwd_roles.iter().any(|&b| b);
    let any_range_grew = diff.range_grew.iter().any(Option::is_some);
    let any_comp_grew = !diff.comp_diff.is_empty();
    let any_self_or_loop_rule = !diff.new_reflexive.is_empty()
        || !diff.new_selfs.is_empty()
        || any_sup_grew
        || any_range_grew
        || any_comp_grew;

    // Phase 1 (Plan): Lock-free scan of `ctx[..old_heads]` collecting all planned updates.
    let mut concls: Vec<(Ex, Concl)> = Vec::new();
    let mut prop_adds: Vec<(Ex, Role, Ex)> = Vec::new();
    let mut disj_adds: Vec<(Ex, u32, Ex)> = Vec::new();
    let mut hit_disj_sets: Vec<u32> = Vec::new();

    for (idx, slot) in ctx[..old_heads].iter_mut().enumerate() {
        tick(1)?;
        let Some(c) = slot.get_mut() else {
            continue;
        };
        let st = c.st.get_mut();
        if !st.init {
            continue;
        }
        let me = idx as Ex;

        // Forward links for newly forward-kept roles must be sent even if `f` is bottom?
        // No: if `f` is bottom, every `e` in `f.back` already received `Sub(BOTTOM)` when
        // `f` became bottom (so `e` is also bottom). Skipping `st.bottom` is sound.
        if st.bottom {
            continue;
        }

        // 1. Subsumer-triggered rules (told, conj, exist, succ_changed, new disjoint sets).
        if has_sub_rules && st.subs.meets(&few, |s| watched.has(s)) {
            let mut matched_disj = false;
            // Iterate whichever side is smaller: `few` (if `Subs::Set` and `few` small) or `st.subs`.
            let check_sub = |s: Ex,
                             concls: &mut Vec<(Ex, Concl)>,
                             prop_adds: &mut Vec<(Ex, Role, Ex)>,
                             hit_disj_sets: &mut Vec<u32>,
                             matched_disj: &mut bool,
                             budget: &mut DiffBudget<'_>,
                             tick: &mut dyn FnMut(usize) -> Result<(), Error>|
             -> Result<(), Error> {
                if !told_sorted.is_empty() {
                    for &(_, rhs) in range_by_first(&told_sorted, s, |p| p.0) {
                        if !st.subs.contains(&rhs) {
                            budget.push_vec(concls, (me, Concl::Sub(rhs)))?;
                        }
                    }
                }
                if !conj_sorted.is_empty() {
                    for &(_, b, k) in range_by_first(&conj_sorted, s, |p| p.0) {
                        if st.subs.contains(&b) && !st.subs.contains(&k) {
                            budget.push_vec(concls, (me, Concl::Sub(k)))?;
                        }
                    }
                }
                if !exist_sorted.is_empty() {
                    for &(_, role, x) in range_by_first(&exist_sorted, s, |p| p.0) {
                        if !st.props.contains(&(role, x)) {
                            budget.push_vec(prop_adds, (me, role, x))?;
                        }
                        #[cfg(test)]
                        let _fan_in = FanInScan::enter();
                        for (r, srcs) in &st.back {
                            tick(1)?;
                            if ix.roles.sub(*r, role) {
                                // A hub filler can have many predecessors, so each one
                                // visited counts toward the next cancellation poll.
                                for &src in &srcs.list {
                                    tick(1)?;
                                    budget.push_vec(concls, (src, Concl::Sub(x)))?;
                                }
                            }
                        }
                    }
                }
                if !succ_sorted.is_empty() {
                    for &(_, r, new_succ) in range_by_first(&succ_sorted, s, |p| p.0) {
                        budget.push_vec(concls, (new_succ, Concl::Back(me, r)))?;
                        if ix.roles.keeps_forward(r) {
                            budget.push_vec(concls, (me, Concl::Fwd(r, new_succ)))?;
                        }
                        if !is_plain && st.real {
                            budget.push_vec(concls, (new_succ, Concl::Real(me)))?;
                        }
                    }
                }
                if !disj_by_member.is_empty() {
                    for &(_, set_id) in range_by_first(&disj_by_member, s, |p| p.0) {
                        budget.push_vec(hit_disj_sets, set_id)?;
                        *matched_disj = true;
                    }
                }
                Ok(())
            };

            match &st.subs {
                saturate::Subs::Set(set) if few.len() * 4 <= set.len() => {
                    for &s in &few {
                        tick(1)?;
                        if set.contains(&s) {
                            check_sub(
                                s,
                                &mut concls,
                                &mut prop_adds,
                                &mut hit_disj_sets,
                                &mut matched_disj,
                                budget,
                                &mut tick,
                            )?;
                        }
                    }
                }
                _ => {
                    for &s in &st.subs {
                        tick(1)?;
                        if watched.has(s) {
                            check_sub(
                                s,
                                &mut concls,
                                &mut prop_adds,
                                &mut hit_disj_sets,
                                &mut matched_disj,
                                budget,
                                &mut tick,
                            )?;
                        }
                    }
                }
            }

            if matched_disj {
                hit_disj_sets.sort_unstable();
                let mut i = 0;
                while i < hit_disj_sets.len() {
                    let set_id = hit_disj_sets[i];
                    let mut j = i + 1;
                    while j < hit_disj_sets.len() && hit_disj_sets[j] == set_id {
                        j += 1;
                    }
                    if j - i >= 2 {
                        // Two distinct members of this new disjointness set are already in `st.subs`.
                        budget.push_vec(&mut concls, (me, Concl::Sub(super::index::BOTTOM)))?;
                    } else {
                        // Exactly one member in `st.subs`: find which one to record in `st.disj`.
                        if let Some(&member) = disjoint[set_id as usize]
                            .iter()
                            .find(|m| st.subs.contains(m))
                        {
                            budget.push_vec(&mut disj_adds, (me, set_id, member))?;
                        }
                    }
                    i = j;
                }
                hit_disj_sets.clear();
            }
        }

        // 2. New reflexive roles.
        if !diff.new_reflexive.is_empty() {
            for &r in &diff.new_reflexive {
                tick(1)?;
                if !st.loops.contains(&r) {
                    budget.push_vec(&mut concls, (me, Concl::Loop(r)))?;
                }
            }
        }

        // 3. Loop-triggered rules (new selfs, new superroles of loops, new ranges of loops, new loop compositions).
        if any_self_or_loop_rule && !st.loops.is_empty() {
            for &r in &st.loops {
                tick(1)?;
                for &(s, x) in &diff.new_selfs {
                    if ix.roles.sub(r, s) && !st.subs.contains(&x) {
                        budget.push_vec(&mut concls, (me, Concl::Sub(x)))?;
                    }
                }
                if any_sup_grew
                    && let Some(gained) = diff.new_sups.get(r as usize)
                    && !gained.is_empty()
                {
                    for &(s, x) in &ix.selfs {
                        if gained.binary_search(&s).is_ok() && !st.subs.contains(&x) {
                            budget.push_vec(&mut concls, (me, Concl::Sub(x)))?;
                        }
                    }
                }
                if any_range_grew
                    && let Some(Some(rng)) = diff.range_grew.get(r as usize)
                    && !st.subs.contains(rng)
                {
                    budget.push_vec(&mut concls, (me, Concl::Sub(*rng)))?;
                }
                if any_comp_grew {
                    for &l2 in &st.loops {
                        diff.comp_diff.for_pair(r, l2, &ix.roles, |t, _| {
                            if !st.loops.contains(&t) {
                                budget.push_vec(&mut concls, (me, Concl::Loop(t)))?;
                            }
                            Ok(())
                        })?;
                    }
                }
            }
        }

        // 4. Backward-link-triggered role hierarchy / forward-link / chain composition rules.
        if diff.roles_changed && !st.back.is_empty() {
            if any_sup_grew && !st.props.is_empty() {
                for (r, srcs) in &st.back {
                    tick(1)?;
                    if let Some(gained) = diff.new_sups.get(*r as usize)
                        && !gained.is_empty()
                    {
                        for &(s, x) in &st.props {
                            if gained.binary_search(&s).is_ok() {
                                for &src in &srcs.list {
                                    tick(1)?;
                                    budget.push_vec(&mut concls, (src, Concl::Sub(x)))?;
                                }
                            }
                        }
                    }
                }
            }
            if any_fwd_role {
                for (r, srcs) in &st.back {
                    tick(1)?;
                    if diff
                        .new_fwd_roles
                        .get(*r as usize)
                        .copied()
                        .unwrap_or(false)
                    {
                        for &src in &srcs.list {
                            tick(1)?;
                            budget.push_vec(&mut concls, (src, Concl::Fwd(*r, me)))?;
                        }
                    }
                }
            }
            if any_comp_grew && !st.fwd.list.is_empty() {
                for (r1, srcs) in &st.back {
                    tick(1)?;
                    for &(r2, f) in &st.fwd.list {
                        tick(1)?;
                        diff.comp_diff.for_pair(*r1, r2, &ix.roles, |t, send_fwd| {
                            for &src in &srcs.list {
                                tick(1)?;
                                budget.push_vec(&mut concls, (f, Concl::Back(src, t)))?;
                                if send_fwd {
                                    budget.push_vec(&mut concls, (src, Concl::Fwd(t, f)))?;
                                }
                                if ix.roles.is_empty_role(t) {
                                    budget.push_vec(
                                        &mut concls,
                                        (src, Concl::Sub(super::index::BOTTOM)),
                                    )?;
                                }
                            }
                            Ok(())
                        })?;
                    }
                }
            }
        }
    }

    // Free planning index scratch before admission & commit.
    let drop_vec = |v: usize, elem: usize, b: &mut DiffBudget<'_>| {
        b.free_scratch(v.saturating_mul(elem));
    };
    drop_vec(few.capacity(), std::mem::size_of::<Ex>(), budget);
    drop(few);
    drop_vec(
        told_sorted.capacity(),
        std::mem::size_of::<(Ex, Ex)>(),
        budget,
    );
    drop(told_sorted);
    drop_vec(
        conj_sorted.capacity(),
        std::mem::size_of::<(Ex, Ex, Ex)>(),
        budget,
    );
    drop(conj_sorted);
    drop_vec(
        exist_sorted.capacity(),
        std::mem::size_of::<(Ex, Role, Ex)>(),
        budget,
    );
    drop(exist_sorted);
    drop_vec(
        succ_sorted.capacity(),
        std::mem::size_of::<(Ex, Role, Ex)>(),
        budget,
    );
    drop(succ_sorted);
    drop_vec(
        disj_by_member.capacity(),
        std::mem::size_of::<(Ex, u32)>(),
        budget,
    );
    drop(disj_by_member);
    drop_vec(hit_disj_sets.capacity(), std::mem::size_of::<u32>(), budget);
    drop(hit_disj_sets);
    drop(watched);
    budget.free_scratch(bits_bytes);

    if concls.is_empty() && prop_adds.is_empty() && disj_adds.is_empty() {
        return Ok(SeedOutcome {
            seeds: Vec::new(),
            seed_count: 0,
        });
    }

    // Deduplicate planned updates and filter already-known conclusions on initialized targets.
    concls.sort_unstable();
    concls.dedup();
    let mut write_idx = 0usize;
    for read_idx in 0..concls.len() {
        tick(1)?;
        let item @ (target, concl) = concls[read_idx];
        let keep = match ctx.get(target as usize).and_then(|s| s.get()) {
            None => true,
            Some(c) => {
                let st = c.st.lock();
                if !st.init {
                    true
                } else if st.bottom {
                    // A bottom context answers a new backward link `Back(e, r)` with `Sub(BOTTOM)`
                    // to `e`, so it keeps that link (for example when a range edit points an
                    // existing successor at a conjunction that is already unsatisfiable). Every
                    // other conclusion is already held by a bottom context.
                    match concl {
                        Concl::Back(e, r) => !st
                            .back
                            .iter()
                            .any(|(br, srcs)| *br == r && srcs.contains_ex(e)),
                        _ => false,
                    }
                } else {
                    match concl {
                        Concl::Sub(d) => !st.subs.contains(&d),
                        Concl::Loop(r) => !st.loops.contains(&r),
                        Concl::Fwd(r, f) => !st.fwd.list.contains(&(r, f)),
                        Concl::Back(e, r) => !st
                            .back
                            .iter()
                            .any(|(br, srcs)| *br == r && srcs.contains_ex(e)),
                        Concl::Real(_) => !st.real,
                        _ => true,
                    }
                }
            }
        };
        if keep {
            concls[write_idx] = item;
            write_idx += 1;
        }
    }
    concls.truncate(write_idx);
    prop_adds.sort_unstable();
    prop_adds.dedup();
    disj_adds.sort_unstable();
    disj_adds.dedup();

    // Phase 2 (Admit): Compute exact worst-case growth for `props`, `disj`, new `Box<Ctx>`,
    // `todo` queues, and `seeds`, and admit BEFORE mutating any context!
    let mut commit_peak_extra = 0usize;

    // 2a. `st.props` growth
    let mut i = 0;
    while i < prop_adds.len() {
        let e = prop_adds[i].0;
        let mut j = i + 1;
        while j < prop_adds.len() && prop_adds[j].0 == e {
            j += 1;
        }
        let add = j - i;
        if let Some(c) = ctx[e as usize].get() {
            let st = c.st.lock();
            commit_peak_extra = commit_peak_extra.saturating_add(vec_growth(
                st.props.len(),
                st.props.capacity(),
                add,
                std::mem::size_of::<(Role, Ex)>(),
            ));
        }
        i = j;
    }

    // 2b. `st.disj` growth
    let mut i = 0;
    while i < disj_adds.len() {
        let e = disj_adds[i].0;
        let mut j = i + 1;
        while j < disj_adds.len() && disj_adds[j].0 == e {
            j += 1;
        }
        let add = j - i;
        if let Some(c) = ctx[e as usize].get() {
            let st = c.st.lock();
            let grow = hash_table_grow_bound(
                st.disj.len(),
                st.disj.capacity(),
                add,
                std::mem::size_of::<(u32, Ex)>(),
            )
            .unwrap_or(usize::MAX);
            commit_peak_extra = commit_peak_extra.saturating_add(grow);
        }
        i = j;
    }

    // 2c. New `Box<Ctx>`, `todo` growth, and `seeds` vector.
    let mut unique_targets = 0usize;
    let mut new_ctx_count = 0usize;
    let mut todo_grow_bytes = 0usize;
    let mut i = 0;
    while i < concls.len() {
        let target = concls[i].0;
        let mut j = i + 1;
        while j < concls.len() && concls[j].0 == target {
            j += 1;
        }
        let add = j - i;
        unique_targets += 1;
        match ctx[target as usize].get() {
            Some(c) => {
                let todo = c.todo.lock();
                todo_grow_bytes = todo_grow_bytes.saturating_add(vec_growth(
                    todo.len(),
                    todo.capacity(),
                    add,
                    std::mem::size_of::<Concl>(),
                ));
            }
            None => {
                new_ctx_count += 1;
                todo_grow_bytes = todo_grow_bytes
                    .saturating_add(add.saturating_mul(std::mem::size_of::<Concl>()));
            }
        }
        i = j;
    }

    let new_ctx_bytes = new_ctx_count.saturating_mul(std::mem::size_of::<Ctx>());
    let seeds_bytes = unique_targets.saturating_mul(std::mem::size_of::<Ex>());
    let queued_bytes = concls.len().saturating_mul(std::mem::size_of::<Concl>());
    let total_commit_extra = commit_peak_extra
        .saturating_add(new_ctx_bytes)
        .saturating_add(todo_grow_bytes)
        .saturating_add(seeds_bytes)
        .saturating_add(queued_bytes);
    budget.check_peak(total_commit_extra)?;

    // Phase 3 (Commit): Infallible mutation of `ctx` and `modified_atomics`.
    let mark_mod = |e: Ex, modified_atomics: &mut [AtomicU64]| {
        if let Some(w) = modified_atomics.get_mut((e as usize) >> 6) {
            *w.get_mut() |= 1u64 << (e & 63);
        }
    };

    // Each context's batch of new property rules grows `st.props` with one reservation,
    // which is the growth that phase 2a admitted (`vec_growth` of the whole batch), so
    // pushing the entries one at a time never doubles past the admitted capacity.
    let mut i = 0;
    while i < prop_adds.len() {
        let e = prop_adds[i].0;
        let mut j = i + 1;
        while j < prop_adds.len() && prop_adds[j].0 == e {
            j += 1;
        }
        if let Some(c) = ctx[e as usize].get_mut() {
            let st = c.st.get_mut();
            st.props.reserve(j - i);
            for &(_, s, x) in &prop_adds[i..j] {
                if !st.props.contains(&(s, x)) {
                    st.props.push((s, x));
                }
            }
            mark_mod(e, modified_atomics);
        }
        i = j;
    }
    for &(e, set_id, member) in &disj_adds {
        if let Some(c) = ctx[e as usize].get_mut() {
            c.st.get_mut().disj.entry(set_id).or_insert(member);
            mark_mod(e, modified_atomics);
        }
    }

    let mut seeds = Vec::with_capacity(unique_targets);
    let seed_count = concls.len();
    let mut i = 0;
    while i < concls.len() {
        let target = concls[i].0;
        let mut j = i + 1;
        while j < concls.len() && concls[j].0 == target {
            j += 1;
        }
        let add = j - i;
        let c = ctx[target as usize].get_or_init(|| Box::new(Ctx::default()));
        let mut todo = c.todo.lock();
        todo.reserve_exact(add);
        for &(_, concl) in &concls[i..j] {
            todo.push(concl);
        }
        drop(todo);
        seeds.push(target);
        mark_mod(target, modified_atomics);
        i = j;
    }

    #[cfg(test)]
    super::retained_norm::DIFF_ADDITIVE_SEEDED.with(|c| c.set(c.get() + seeds.len()));

    Ok(SeedOutcome { seeds, seed_count })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::classify::index::{Axioms, Interner, normalize};
    use crate::ofn_read;
    use std::sync::Arc;
    use std::sync::atomic::AtomicBool;

    #[test]
    fn diff_el_skips_unchanged_comp_on_range_edit_and_propagates_comp_refusal() {
        // 1. Range-only edit with 300 unrelated chains skips composition diff cleanly.
        let n = 300usize;
        let mut base = String::from("Prefix(:=<http://ex.org/>)\nOntology(\n");
        for i in 0..n {
            base.push_str(&format!(
                "SubObjectPropertyOf(ObjectPropertyChain(:a{i} :b{i}) :c{i})\n"
            ));
        }
        let mut base_src = base.clone();
        base_src.push(')');
        let mut range_src = base;
        range_src.push_str("ObjectPropertyRange(:c0 :Rng)\n)");

        let build_ix = |src: &str| {
            let doc = ofn_read::parse(src).unwrap();
            let mut it = Interner::new();
            let mut ax = Axioms::default();
            for a in &doc.axioms {
                assert!(normalize(&a.kind, &mut it, &mut ax).is_none());
            }
            Index::build(&ax, &mut it, None, &|| false).unwrap()
        };
        let old_ix = build_ix(&base_src);
        let new_ix = build_ix(&range_src);

        let limits = Limits::default();
        let mut budget = DiffBudget::new(&limits, 0, 0);
        let diff = diff_indices(&old_ix, &new_ix, 0, 0, false, &limits, &mut budget)
            .unwrap()
            .expect("range-only edit must produce monotone diff");
        assert!(
            diff.comp_diff.pairs.is_empty() && diff.comp_diff.left_sig.is_empty(),
            "range-only edit must skip composition diff completely"
        );

        // 2. Multi-row composition diff under tight memory and cancellation propagates
        //    `Err(Error::Memory)` / `Err(Error::Cancelled)` separately from `Ok(None)`.
        let mut multi_old = String::from("Prefix(:=<http://ex.org/>)\nOntology(\n");
        for i in 0..32 {
            multi_old.push_str(&format!(
                "SubObjectPropertyOf(:L :a{i})\n\
                 SubObjectPropertyOf(:R :b{i})\n\
                 SubObjectPropertyOf(ObjectPropertyChain(:a{i} :b{i}) :t{i})\n"
            ));
        }
        let mut multi_new = multi_old.clone();
        multi_old.push(')');
        multi_new.push_str("SubObjectPropertyOf(ObjectPropertyChain(:a0 :b0) :extra)\n)");
        let old_m = build_ix(&multi_old);
        let new_m = build_ix(&multi_new);

        // Tight memory limit that fits the header arrays but refuses multi-row scratch growth.
        let full_limits = Limits::default();
        let mut full_budget = DiffBudget::new(&full_limits, 0, 0);
        let full_diff = diff_indices(&old_m, &new_m, 0, 0, false, &full_limits, &mut full_budget)
            .unwrap()
            .expect("unbounded multi-row diff succeeds");
        assert!(!full_diff.comp_diff.pairs.is_empty());

        let tight_limits = Limits {
            max_memory: Some(256),
            ..Limits::default()
        };
        let mut tight_budget = DiffBudget::new(&tight_limits, 0, 0);
        let mem_res = diff_indices(
            &old_m,
            &new_m,
            0,
            0,
            false,
            &tight_limits,
            &mut tight_budget,
        );
        assert!(
            matches!(mem_res, Err(Error::Memory { .. })),
            "memory refusal during diff_indices composition lookup must return Err(Error::Memory), got {:?}",
            mem_res.as_ref().map(|o| o.is_some())
        );

        let cancel = Arc::new(AtomicBool::new(true));
        let cancel_flag = Arc::clone(&cancel);
        let cancel_limits = Limits {
            cancelled: Some(Arc::new(move || {
                cancel_flag.load(std::sync::atomic::Ordering::Relaxed)
            })),
            ..Limits::default()
        };
        // Build a chain edit with enough rows to cross POLL_INVALIDATE during composition lookup.
        let mut big_old = String::from("Prefix(:=<http://ex.org/>)\nOntology(\n");
        for i in 0..256 {
            big_old.push_str(&format!(
                "SubObjectPropertyOf(:L :a{i})\n\
                 SubObjectPropertyOf(:R :b{i})\n\
                 SubObjectPropertyOf(ObjectPropertyChain(:a{i} :b{i}) :t{i})\n"
            ));
        }
        let mut big_new = big_old.clone();
        big_old.push(')');
        big_new.push_str("SubObjectPropertyOf(ObjectPropertyChain(:a0 :b0) :extra)\n)");
        let old_big = build_ix(&big_old);
        let new_big = build_ix(&big_new);
        let mut cancel_budget = DiffBudget::new(&cancel_limits, 0, 0);
        let cancel_res = diff_indices(
            &old_big,
            &new_big,
            0,
            0,
            false,
            &cancel_limits,
            &mut cancel_budget,
        );
        assert!(
            matches!(cancel_res, Err(Error::Cancelled)),
            "cancellation during diff_indices must return Err(Error::Cancelled)"
        );
    }
}
