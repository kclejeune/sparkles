//! Union-Find canonical equivalence-class compression for `owl:sameAs`.
//!
//! When an OWL 2 RL (or equivalent Datalog) rule set includes the equality congruence
//! rules (`eq-sym`, `eq-trans`, `eq-rep-s`, `eq-rep-p`, `eq-rep-o`), explicit
//! materialization of a `k`-member `owl:sameAs` clique derives `O(k^2)` `owl:sameAs`
//! pairs and duplicates every incident triple `O(k)` or `O(k^2)` times across the
//! derived tier.
//!
//! [`EquivTable`] replaces that explicit blowup during semi-naive fixpoint evaluation
//! with a flat, small-to-large disjoint-set table. Each equivalence class has one
//! canonical representative `rep(x)`. Because merging always moves the smaller class
//! into the larger class and eagerly flattens its parent pointers, total merge work is
//! `O(k log k)`, `rep(x)` is a single `O(1)` immutable hash lookup (safe to share
//! across Rayon workers without locks or atomics), and memory stays `O(k)`.
//!
//! Every derived triple `(s, p, o)` with `p != owl:sameAs` is canonicalized to
//! `[rep(s), rep(p), rep(o)]` in the derived tier, while `owl:sameAs` heads merge
//! classes in `EquivTable`. At output or query boundaries, callers either query the
//! compressed closure directly in `O(1)` / `O(|class|)` without expansion
//! ([`crate::CompressedClosure`]) or stream-expand the disjoint equivalence classes
//! with zero deduplication hash tables.

use crate::budget::{Budget, BudgetFailure, Held, table_bytes, table_grown};
use crate::builtins::BuiltinKind;
use crate::engine::{Atom, CHead, CRule, Slot, reads_lists};
use crate::graph::Triple;
use crate::terms::{Kind, Terms};
use oxrdf::Term;
use oxrdf::vocab::rdf;
use rustc_hash::{FxHashMap, FxHashSet};
use std::mem::size_of;
use std::sync::Arc;

pub(crate) const OWL_SAME_AS: &str = "http://www.w3.org/2002/07/owl#sameAs";

/// Returned when a run with `owl:sameAs` compression meets an edge case whose exact
/// rule semantics require un-compressed evaluation (for example, a literal merged into
/// a `sameAs` class, `owl:sameAs` itself aliased to another term, two distinct rule
/// constants merged together, or list cells merged while rules read lists). The caller
/// restarts the derivation cleanly without `sameAs` compression.
#[derive(Debug)]
pub(crate) struct RestartSameAs(&'static str);

impl RestartSameAs {
    pub(crate) fn new(reason: &'static str) -> Self {
        Self(reason)
    }
}

impl std::fmt::Display for RestartSameAs {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "owl:sameAs compression fallback ({}): restarting without sameAs compression",
            self.0
        )
    }
}

impl std::error::Error for RestartSameAs {}

/// Result of attempting to merge two terms in [`EquivTable`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum UnionOutcome {
    /// Both terms already belonged to the same equivalence class (or were identical).
    Unchanged,
    /// Two distinct pinned rule constants attempted to merge; caller must fall back.
    PinnedConflict,
    /// Two distinct classes merged. `demoted` is no longer a canonical representative
    /// and now maps to `kept`. `kept_was_singleton` is true when `kept` transitioned
    /// from a singleton (class size 1) to a multi-member class (size >= 2).
    Merged {
        demoted: u64,
        kept: u64,
        kept_was_singleton: bool,
    },
}

/// Flat small-to-large Union-Find over `owl:sameAs` equivalence classes.
///
/// Only terms that belong to a non-trivial equivalence class (size >= 2) are stored in
/// `parent` and `classes`. Terms absent from `parent` are singleton classes representing
/// themselves. Every entry in `parent` points directly to its class's canonical root
/// (path length 1), so [`rep`](Self::rep) is immutable (`&self`) and `O(1)`.
pub(crate) struct EquivTable {
    same_as: u64,
    irreflexive: bool,
    parent: FxHashMap<u64, u64>,
    classes: FxHashMap<u64, Vec<u64>>,
    /// Incremental byte capacity sum of all `Vec<u64>` values in `classes`, keeping
    /// `heap_bytes()` strictly `O(1)` per union even with many disjoint small classes.
    member_vec_bytes: usize,
    pinned: FxHashSet<u64>,
    /// Terms `x` with an asserted base triple `(x, owl:sameAs, x)`.
    base_self_same_as: FxHashSet<u64>,
    /// Terms `x` with a rule-derived ground diagonal `(x, owl:sameAs, x)`.
    derived_self_exact: FxHashSet<u64>,
    /// Canonical roots `r` whose entire equivalence class derives `(m, owl:sameAs, m)`
    /// via a non-ground rule head without `notEqual`.
    derived_self_classes: FxHashSet<u64>,
    held: Held,
    merges: u64,
}

impl EquivTable {
    pub(crate) fn new(
        same_as: u64,
        irreflexive: bool,
        pinned: FxHashSet<u64>,
        budget: &Arc<Budget>,
    ) -> Result<Self, BudgetFailure> {
        let pinned_bytes = table_bytes(pinned.capacity(), size_of::<u64>());
        let held = Held::try_new(budget, pinned_bytes)?;
        Ok(Self {
            same_as,
            irreflexive,
            parent: FxHashMap::default(),
            classes: FxHashMap::default(),
            member_vec_bytes: 0,
            pinned,
            base_self_same_as: FxHashSet::default(),
            derived_self_exact: FxHashSet::default(),
            derived_self_classes: FxHashSet::default(),
            held,
            merges: 0,
        })
    }

    #[inline]
    pub(crate) fn heap_bytes(&self) -> usize {
        table_bytes(self.parent.capacity(), size_of::<(u64, u64)>())
            + table_bytes(self.classes.capacity(), size_of::<(u64, Vec<u64>)>())
            + self.member_vec_bytes
            + table_bytes(self.pinned.capacity(), size_of::<u64>())
            + table_bytes(self.base_self_same_as.capacity(), size_of::<u64>())
            + table_bytes(self.derived_self_exact.capacity(), size_of::<u64>())
            + table_bytes(self.derived_self_classes.capacity(), size_of::<u64>())
    }

    #[inline]
    pub(crate) fn same_as_id(&self) -> u64 {
        self.same_as
    }

    #[inline]
    pub(crate) fn irreflexive(&self) -> bool {
        self.irreflexive
    }

    /// Whether there are no plural equivalence classes and no rule-derived diagonal
    /// `owl:sameAs` self-pairs to expand at output boundaries.
    #[inline]
    pub(crate) fn is_empty(&self) -> bool {
        self.classes.is_empty()
            && self.derived_self_exact.is_empty()
            && self.derived_self_classes.is_empty()
    }

    /// Record an asserted base triple `(x, owl:sameAs, x)`.
    pub(crate) fn record_base_self(&mut self, x: u64) -> Result<(), BudgetFailure> {
        if self.base_self_same_as.contains(&x) {
            return Ok(());
        }
        let add = set_growth_bytes(&self.base_self_same_as, 1);
        self.held.try_grow(add)?;
        self.base_self_same_as.reserve(1);
        self.base_self_same_as.insert(x);
        self.held.set(self.heap_bytes())?;
        Ok(())
    }

    /// Record a rule-derived ground diagonal `(x, owl:sameAs, x)`. Returns `true` if newly
    /// recorded (not already present as a base or derived self-triple).
    pub(crate) fn record_derived_self_exact(&mut self, x: u64) -> Result<bool, BudgetFailure> {
        if self.derived_self_exact.contains(&x) || self.base_self_same_as.contains(&x) {
            return Ok(false);
        }
        let add = set_growth_bytes(&self.derived_self_exact, 1);
        self.held.try_grow(add)?;
        self.derived_self_exact.reserve(1);
        self.derived_self_exact.insert(x);
        self.held.set(self.heap_bytes())?;
        Ok(true)
    }

    /// Record a rule-derived class-wide diagonal `(m, owl:sameAs, m)` for every member `m`
    /// of `x`'s equivalence class. Returns `true` if newly recorded.
    pub(crate) fn record_derived_self_class(&mut self, x: u64) -> Result<bool, BudgetFailure> {
        let r = self.rep(x);
        if self.derived_self_classes.contains(&r) {
            return Ok(false);
        }
        let add = set_growth_bytes(&self.derived_self_classes, 1);
        self.held.try_grow(add)?;
        self.derived_self_classes.reserve(1);
        self.derived_self_classes.insert(r);
        self.held.set(self.heap_bytes())?;
        Ok(true)
    }

    /// Whether the exact RDF closure contains the diagonal triple `(x, owl:sameAs, x)`.
    #[inline]
    pub(crate) fn has_self_triple(&self, x: u64) -> bool {
        if self.base_self_same_as.contains(&x) || self.derived_self_exact.contains(&x) {
            return true;
        }
        let r = self.rep(x);
        if self.derived_self_classes.contains(&r) {
            return true;
        }
        !self.irreflexive && self.is_plural_root(r)
    }

    /// Whether the exact RDF closure contains the triple `(x, owl:sameAs, y)`.
    #[inline]
    pub(crate) fn has_same_as_triple(&self, x: u64, y: u64) -> bool {
        if x == y {
            self.has_self_triple(x)
        } else {
            self.same_as(x, y)
        }
    }

    /// All terms `x` for which `(x, owl:sameAs, x)` is in the exact RDF closure (asserted
    /// or derived), in ascending ID order with no duplicates.
    pub(crate) fn all_self_triples(&self) -> Vec<u64> {
        let mut out: Vec<u64> = Vec::new();
        out.extend(self.base_self_same_as.iter().copied());
        out.extend(self.derived_self_exact.iter().copied());
        for &r in &self.derived_self_classes {
            if let Some(ms) = self.classes.get(&r) {
                out.extend(ms.iter().copied());
            } else {
                out.push(r);
            }
        }
        if !self.irreflexive {
            for ms in self.classes.values() {
                out.extend(ms.iter().copied());
            }
        }
        out.sort_unstable();
        out.dedup();
        out
    }

    /// Derived diagonal `owl:sameAs` terms (`(x, owl:sameAs, x)` not asserted in `base`
    /// and not already emitted by a reflexive `!irreflexive` plural class), sorted and
    /// deduplicated, charged to `budget`, polling `stopped` during class walks.
    pub(crate) fn try_extra_derived_selfs(
        &self,
        budget: &Arc<Budget>,
        stopped: &dyn Fn() -> bool,
    ) -> anyhow::Result<(Vec<u64>, Held)> {
        if stopped() {
            anyhow::bail!("reasoning cancelled");
        }
        let mut ticks = 0usize;
        let mut check_cancel = || -> anyhow::Result<()> {
            ticks += 1;
            if ticks & 0x3FF == 0 && stopped() {
                anyhow::bail!("reasoning cancelled");
            }
            Ok(())
        };
        let mut cap = self.derived_self_exact.len();
        for &r in &self.derived_self_classes {
            check_cancel()?;
            cap = cap.saturating_add(self.classes.get(&r).map_or(1, Vec::len));
        }
        let held = Held::try_new(budget, cap * size_of::<u64>())?;
        let mut out = Vec::with_capacity(cap);
        for &x in &self.derived_self_exact {
            check_cancel()?;
            let covered_by_plural = !self.irreflexive && self.is_plural(x);
            if !covered_by_plural && !self.base_self_same_as.contains(&x) {
                out.push(x);
            }
        }
        for &r in &self.derived_self_classes {
            check_cancel()?;
            let covered_by_plural = !self.irreflexive && self.is_plural_root(r);
            if covered_by_plural {
                continue;
            }
            if let Some(ms) = self.classes.get(&r) {
                for &m in ms {
                    check_cancel()?;
                    if !self.base_self_same_as.contains(&m) {
                        out.push(m);
                    }
                }
            } else if !self.base_self_same_as.contains(&r) {
                out.push(r);
            }
        }
        if stopped() {
            anyhow::bail!("reasoning cancelled");
        }
        out.sort_unstable();
        out.dedup();
        Ok((out, held))
    }

    #[inline]
    pub(crate) fn class_count(&self) -> usize {
        self.classes.len()
    }

    #[inline]
    pub(crate) fn member_count(&self) -> usize {
        self.parent.len()
    }

    /// Canonical representative of `x` in `O(1)`.
    #[inline]
    pub(crate) fn rep(&self, x: u64) -> u64 {
        if self.parent.is_empty() {
            return x;
        }
        self.parent.get(&x).copied().unwrap_or(x)
    }

    /// Whether `x` is the canonical representative of its equivalence class.
    #[inline]
    pub(crate) fn is_rep(&self, x: u64) -> bool {
        self.rep(x) == x
    }

    /// Whether `x` belongs to an equivalence class with at least 2 distinct members.
    #[inline]
    pub(crate) fn is_plural(&self, x: u64) -> bool {
        !self.parent.is_empty() && self.parent.contains_key(&x)
    }

    /// Whether `x` is the canonical representative of a class with at least 2 members.
    #[inline]
    pub(crate) fn is_plural_root(&self, x: u64) -> bool {
        !self.classes.is_empty() && self.classes.contains_key(&x)
    }

    /// Whether `a` and `b` are equivalent (`a == b` or in the same `owl:sameAs` class).
    #[inline]
    pub(crate) fn same_as(&self, a: u64, b: u64) -> bool {
        a == b || self.rep(a) == self.rep(b)
    }

    /// Canonicalize all three positions of a triple.
    #[inline]
    pub(crate) fn canonical(&self, t: Triple) -> Triple {
        if self.parent.is_empty() {
            return t;
        }
        [self.rep(t[0]), self.rep(t[1]), self.rep(t[2])]
    }

    /// Members of `x`'s equivalence class if `x` is in a multi-member class, or `None`
    /// if `x` is a singleton.
    #[inline]
    pub(crate) fn members(&self, x: u64) -> Option<&[u64]> {
        if self.classes.is_empty() {
            return None;
        }
        self.classes.get(&self.rep(x)).map(Vec::as_slice)
    }

    /// Number of members in `x`'s equivalence class (`1` for singletons).
    #[inline]
    pub(crate) fn class_size(&self, x: u64) -> usize {
        self.members(x).map_or(1, |m| m.len())
    }

    /// Budget-charged sorted list of all plural class roots.
    pub(crate) fn try_sorted_roots(
        &self,
        budget: &Arc<Budget>,
    ) -> Result<(Vec<u64>, Held), BudgetFailure> {
        let n = self.classes.len();
        let held = Held::try_new(budget, n * size_of::<u64>())?;
        let mut roots = Vec::with_capacity(n);
        roots.extend(self.classes.keys().copied());
        roots.sort_unstable();
        Ok((roots, held))
    }

    /// Budget-charged list of all terms currently mapped to a representative other than
    /// themselves.
    pub(crate) fn try_non_rep_members(
        &self,
        budget: &Arc<Budget>,
    ) -> Result<(Vec<u64>, Held), BudgetFailure> {
        let n = self.parent.len().saturating_sub(self.classes.len());
        let held = Held::try_new(budget, n * size_of::<u64>())?;
        let mut out = Vec::with_capacity(n);
        out.extend(
            self.parent
                .iter()
                .filter_map(|(&m, &r)| (m != r).then_some(m)),
        );
        Ok((out, held))
    }

    /// Sort each equivalence class member list in ascending ID order so expansion and
    /// queries are deterministic regardless of union order.
    pub(crate) fn sort_all_classes(&mut self) {
        for members in self.classes.values_mut() {
            members.sort_unstable();
        }
    }

    /// Merge the equivalence classes of `a` and `b`, charging any allocation growth to
    /// the budget before mutating. Runs in `O(min(|class(a)|, |class(b)|))` with `O(1)`
    /// budget reconciliation.
    pub(crate) fn union(&mut self, a: u64, b: u64) -> Result<UnionOutcome, BudgetFailure> {
        if a == b {
            return Ok(UnionOutcome::Unchanged);
        }
        let ra = self.rep(a);
        let rb = self.rep(b);
        if ra == rb {
            return Ok(UnionOutcome::Unchanged);
        }
        let pa = self.pinned.contains(&ra);
        let pb = self.pinned.contains(&rb);
        if pa && pb {
            return Ok(UnionOutcome::PinnedConflict);
        }
        let sa = self.classes.get(&ra).map_or(1, Vec::len);
        let sb = self.classes.get(&rb).map_or(1, Vec::len);
        let (kept, demoted) = if pa {
            (ra, rb)
        } else if pb {
            (rb, ra)
        } else if sa > sb || (sa == sb && ra < rb) {
            (ra, rb)
        } else {
            (rb, ra)
        };

        let kept_in = self.classes.contains_key(&kept);
        let demoted_in = self.classes.contains_key(&demoted);
        let kept_was_singleton = !kept_in;
        let migrate_self_class = self.derived_self_classes.contains(&demoted)
            && !self.derived_self_classes.contains(&kept);
        let self_class_add = if migrate_self_class {
            set_growth_bytes(&self.derived_self_classes, 1)
        } else {
            0
        };

        match (kept_in, demoted_in) {
            (false, false) => {
                // Both are singletons: add 2 entries to `parent`, 1 entry to `classes`,
                // and a 2-element member Vec.
                let parent_add = map_growth_bytes(&self.parent, 2);
                let classes_add = map_growth_bytes(&self.classes, 1);
                let vec_bytes = 2 * size_of::<u64>();
                self.held
                    .try_grow(parent_add + classes_add + vec_bytes + self_class_add)?;
                self.parent.reserve(2);
                self.classes.reserve(1);
                self.parent.insert(kept, kept);
                self.parent.insert(demoted, kept);
                let members = vec![kept, demoted];
                self.member_vec_bytes += members.capacity() * size_of::<u64>();
                self.classes.insert(kept, members);
            }
            (true, false) => {
                // `kept` is plural, `demoted` is singleton: add 1 entry to `parent` and
                // push `demoted` to `classes[kept]`.
                let parent_add = map_growth_bytes(&self.parent, 1);
                let vec_add = vec_growth_bytes(&self.classes[&kept], 1);
                self.held.try_grow(parent_add + vec_add + self_class_add)?;
                self.parent.reserve(1);
                self.parent.insert(demoted, kept);
                let v = self.classes.get_mut(&kept).expect("present");
                let old_bytes = v.capacity() * size_of::<u64>();
                v.push(demoted);
                let new_bytes = v.capacity() * size_of::<u64>();
                self.member_vec_bytes = self.member_vec_bytes - old_bytes + new_bytes;
            }
            (false, true) => {
                // `kept` is singleton (pinned), `demoted` is plural: move `demoted`'s
                // Vec under `kept`, push `kept`, and flatten all parent pointers to `kept`.
                let parent_add = map_growth_bytes(&self.parent, 1);
                let classes_add = map_growth_bytes(&self.classes, 1);
                let vec_add = vec_growth_bytes(&self.classes[&demoted], 1);
                self.held
                    .try_grow(parent_add + classes_add + vec_add + self_class_add)?;
                self.parent.reserve(1);
                let mut members = self.classes.remove(&demoted).expect("present");
                let old_bytes = members.capacity() * size_of::<u64>();
                for &m in &members {
                    if let Some(slot) = self.parent.get_mut(&m) {
                        *slot = kept;
                    }
                }
                self.parent.insert(kept, kept);
                members.push(kept);
                let new_bytes = members.capacity() * size_of::<u64>();
                self.member_vec_bytes = self.member_vec_bytes - old_bytes + new_bytes;
                self.classes.insert(kept, members);
            }
            (true, true) => {
                // Both are plural: charge growth of `classes[kept]` BEFORE removing `demoted`.
                let add_len = self.classes[&demoted].len();
                let vec_add = vec_growth_bytes(&self.classes[&kept], add_len);
                self.held.try_grow(vec_add + self_class_add)?;
                let small = self.classes.remove(&demoted).expect("present");
                let small_bytes = small.capacity() * size_of::<u64>();
                for &m in &small {
                    if let Some(slot) = self.parent.get_mut(&m) {
                        *slot = kept;
                    }
                }
                let kept_vec = self.classes.get_mut(&kept).expect("present");
                let old_bytes = kept_vec.capacity() * size_of::<u64>();
                kept_vec.extend_from_slice(&small);
                let new_bytes = kept_vec.capacity() * size_of::<u64>();
                drop(small);
                self.member_vec_bytes = self.member_vec_bytes - small_bytes - old_bytes + new_bytes;
            }
        }
        if self.derived_self_classes.remove(&demoted) {
            self.derived_self_classes.insert(kept);
        }
        self.merges += 1;
        let actual = self.heap_bytes();
        self.held.set(actual)?;
        Ok(UnionOutcome::Merged {
            demoted,
            kept,
            kept_was_singleton,
        })
    }

    /// Re-charge this table to a new budget (used when transferring a graph).
    pub(crate) fn charge_to(&mut self, budget: &Arc<Budget>) -> Result<(), BudgetFailure> {
        let mut h = Held::new(budget);
        h.grow(self.heap_bytes())?;
        self.held = h;
        Ok(())
    }
}

fn map_growth_bytes<K, V>(map: &FxHashMap<K, V>, add: usize) -> usize {
    let cap = map.capacity();
    let len = map.len();
    let next = table_grown(cap, len, add);
    if next == cap {
        0
    } else {
        table_bytes(next, size_of::<(K, V)>())
    }
}

fn set_growth_bytes<T>(set: &FxHashSet<T>, add: usize) -> usize {
    let cap = set.capacity();
    let len = set.len();
    let next = table_grown(cap, len, add);
    if next == cap {
        0
    } else {
        table_bytes(next, size_of::<T>())
    }
}

fn vec_growth_bytes<T>(v: &Vec<T>, add: usize) -> usize {
    let need = v.len() + add;
    if need <= v.capacity() {
        0
    } else {
        let next = (v.capacity() * 2).max(need).max(4);
        next * size_of::<T>()
    }
}

/// A unary class/property equivalence rule of the form
/// `(?x owl:sameAs ?y), notEqual(?x, ?y), (?x P O) -> (?x H ?y)`
/// (such as `eq-class` and `eq-prop` in `owl-rl.rules`).
#[derive(Clone, Copy, Debug)]
pub(crate) struct UnaryEqRule {
    pub guard_p: u64,
    pub guard_o: u64,
    pub head_p: u64,
}

/// How a non-replaced rule may emit diagonal `(x, owl:sameAs, x)` triples when its head
/// endpoints share the same canonical representative.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SameAsSelfMode {
    /// Rule cannot derive diagonal `(x, owl:sameAs, x)` (e.g., guarded by `notEqual(s, o)`
    /// or has no `owl:sameAs` head).
    None,
    /// Rule has ground constant head `(Const(c), owl:sameAs, Const(c))` without `notEqual`.
    Exact,
    /// Rule has non-ground `owl:sameAs` head without `notEqual` — applies to the entire
    /// equivalence class of the emitted canonical representative.
    Class,
}

/// Detected `owl:sameAs` compression plan for a compiled rule set.
#[derive(Debug)]
pub(crate) struct SameAsPlan {
    pub same_as: u64,
    pub irreflexive: bool,
    /// Rule indices completely replaced by Union-Find canonical compression.
    pub replaced: FxHashSet<usize>,
    /// Rules like `eq-class` / `eq-prop` evaluated directly over plural class roots.
    pub unary_eq: Vec<UnaryEqRule>,
    /// Remaining rules containing `notEqual` that can newly fire when a term transitions
    /// from a singleton class to a plural class.
    pub plural_sensitive: Vec<usize>,
    /// Rules whose datatype or named-individual guard can newly fire
    /// whenever an equivalence class gains a member.
    pub member_sensitive: Vec<usize>,
    /// Per non-replaced rule index: whether emitting `(x, owl:sameAs, x)` is exact,
    /// class-wide, or impossible.
    pub self_mode: Vec<SameAsSelfMode>,
    /// If the rule set contains `rdf1` (`(?x ?p ?y) -> (?p rdf:type rdf:Property)`), the
    /// triple `[owl:sameAs, rdf:type, rdf:Property]` to emit whenever any `owl:sameAs`
    /// triple exists in the input or derivation.
    pub rdf1_triple: Option<Triple>,
    /// Constant term IDs referenced by non-replaced rules; kept as canonical roots
    /// when merged with non-constants.
    pub pinned: FxHashSet<u64>,
    /// `rdf:first`, `rdf:rest`, `rdf:nil` when any rule reads RDF lists.
    pub list_ids: Option<[u64; 3]>,
}

impl SameAsPlan {
    /// Detect whether `rules` admit Union-Find `owl:sameAs` canonical compression.
    pub(crate) fn detect(
        rules: &[CRule],
        terms: &Terms,
        magic: Option<&FxHashSet<u64>>,
    ) -> Result<Option<(SameAsPlan, SameAsSchemaGuard)>, BudgetFailure> {
        if magic.is_some() {
            return Ok(None);
        }
        if !crate::closure::Closures::admits(rules, terms)? {
            return Ok(None);
        }
        // Only activate when every builtin in the program is compatible with canonical
        // IRI/BNode equivalence (no lexical/bnode-inspection builtins). `canonicalValue`
        // reads literals alone, which a class never holds while compression is on. The tail
        // builtins of relations (item 517) bind and intern columns as values; a merge
        // re-interns the tails that hold a demoted term (`Terms::canonical_tails`).
        for r in rules {
            for b in &r.builtins {
                if !matches!(
                    b.kind,
                    BuiltinKind::NotEqual
                        | BuiltinKind::Equal
                        | BuiltinKind::NotLiteral
                        | BuiltinKind::IsLiteral
                        | BuiltinKind::IsDType
                        | BuiltinKind::NotDType
                        | BuiltinKind::ListMember
                        | BuiltinKind::ListForAll
                        | BuiltinKind::CanonicalValue
                        | BuiltinKind::SwrlNamed
                        | BuiltinKind::SwrlValue
                        | BuiltinKind::SwrlTest
                        | BuiltinKind::SwrlFunction
                        | BuiltinKind::RelTail
                        | BuiltinKind::RelTuple
                ) {
                    return Ok(None);
                }
            }
        }
        let same_as = terms.id_for(&Term::NamedNode(oxrdf::NamedNode::new_unchecked(
            OWL_SAME_AS,
        )))?;
        let guard = SameAsSchemaGuard::new(same_as, terms)?;
        let rdf_property = terms.id_for(&Term::NamedNode(rdf::PROPERTY.into_owned()))?;
        let sym_prop = terms.id_for(&Term::NamedNode(oxrdf::NamedNode::new_unchecked(
            "http://www.w3.org/2002/07/owl#SymmetricProperty",
        )))?;

        let mut eq_sym: Option<usize> = None;
        let mut eq_trans: Option<(usize, bool)> = None;
        let mut eq_rep_s: Option<(usize, bool)> = None;
        let mut eq_rep_p: Option<usize> = None;
        let mut eq_rep_o: Option<(usize, bool)> = None;
        let mut unary_eq: Vec<UnaryEqRule> = Vec::new();
        let mut replaced: FxHashSet<usize> = FxHashSet::default();

        for (i, r) in rules.iter().enumerate() {
            if is_eq_sym(r, same_as) {
                eq_sym = Some(i);
                replaced.insert(i);
            } else if let Some(irr) = match_eq_trans(r, same_as) {
                eq_trans = Some((i, irr));
                replaced.insert(i);
            } else if let Some(skips) = match_eq_rep(r, same_as, 0) {
                eq_rep_s = Some((i, skips));
                replaced.insert(i);
            } else if match_eq_rep(r, same_as, 1).is_some() {
                eq_rep_p = Some(i);
                replaced.insert(i);
            } else if let Some(skips) = match_eq_rep(r, same_as, 2) {
                eq_rep_o = Some((i, skips));
                replaced.insert(i);
            } else if let Some(u) = match_unary_eq(r, same_as) {
                unary_eq.push(u);
                replaced.insert(i);
            }
        }

        // All 5 congruence rules must be present so canonical rewriting is both sound
        // and complete for the rule set.
        let (
            Some(_),
            Some((_, trans_irr)),
            Some((_, rep_s_skips)),
            Some(_),
            Some((_, rep_o_skips)),
        ) = (eq_sym, eq_trans, eq_rep_s, eq_rep_p, eq_rep_o)
        else {
            return Ok(None);
        };
        // Plural equivalence classes omit reflexive `(x, sameAs, x)` triples only when
        // `eq-trans` has `notEqual(?x, ?z)` AND `eq-rep-s`/`eq-rep-o` skip `owl:sameAs`.
        let irreflexive = trans_irr && rep_s_skips && rep_o_skips;

        let mut pinned: FxHashSet<u64> = FxHashSet::default();
        let mut plural_sensitive: Vec<usize> = Vec::new();
        let mut member_sensitive: Vec<usize> = Vec::new();
        let mut self_mode = vec![SameAsSelfMode::None; rules.len()];
        let mut rdf1_triple: Option<Triple> = None;

        // Validate every non-replaced rule for exact semantic equivalence under canonical
        // compression:
        // 1. No direct `owl:sameAs` body atom.
        // 2. Every variable-predicate body atom must either be `rdf1`, `prp-symp`, or
        //    have its predicate variable excluded from `owl:sameAs` by `SameAsSchemaGuard`.
        // 3. No variable may appear in multiple `notEqual` builtins or overlap across
        //    `notEqual` / `equal` / `isDType` / `notDType` builtins (preventing correlated
        //    multi-variable inequalities like a 3-clique `notEqual` triangle from firing on
        //    a 2-member equivalence class).
        for (i, r) in rules.iter().enumerate() {
            if replaced.contains(&i) {
                continue;
            }
            if r.atoms.iter().any(|a| a.p == Slot::Const(same_as)) {
                return Ok(None);
            }
            if !rule_var_predicates_safe(r, same_as, &guard, rdf_property, sym_prop) {
                return Ok(None);
            }
            if is_rdf1(r, guard.rdf_type, rdf_property) {
                rdf1_triple = Some([same_as, guard.rdf_type, rdf_property]);
            }
            if !rule_builtins_safe(r) {
                return Ok(None);
            }
            let Some(mode) = rule_same_as_self_mode(r, same_as, &guard, sym_prop) else {
                return Ok(None);
            };
            self_mode[i] = mode;

            for a in &r.atoms {
                for s in [a.s, a.p, a.o] {
                    if let Slot::Const(c) = s
                        && c != same_as
                    {
                        pinned.insert(c);
                    }
                }
            }
            for b in &r.builtins {
                for &s in &b.args {
                    if let Slot::Const(c) = s
                        && c != same_as
                    {
                        pinned.insert(c);
                    }
                }
            }
            for h in &r.head {
                if let CHead::Triple(s, p, o) = h {
                    for slot in [*s, *p, *o] {
                        if let Slot::Const(c) = slot
                            && c != same_as
                        {
                            pinned.insert(c);
                        }
                    }
                }
            }
            if is_plural_sensitive(r, same_as) {
                plural_sensitive.push(i);
            }
            if is_member_sensitive(r) {
                member_sensitive.push(i);
            }
        }

        let list_ids = if rules.iter().any(reads_lists) {
            let first = terms.id_for(&Term::NamedNode(rdf::FIRST.into_owned()))?;
            let rest = terms.id_for(&Term::NamedNode(rdf::REST.into_owned()))?;
            let nil = terms.id_for(&Term::NamedNode(rdf::NIL.into_owned()))?;
            pinned.insert(first);
            pinned.insert(rest);
            pinned.insert(nil);
            Some([first, rest, nil])
        } else {
            None
        };

        Ok(Some((
            SameAsPlan {
                same_as,
                irreflexive,
                replaced,
                unary_eq,
                plural_sensitive,
                member_sensitive,
                self_mode,
                rdf1_triple,
                pinned,
                list_ids,
            },
            guard,
        )))
    }

    #[inline]
    pub(crate) fn replaces(&self, ri: usize) -> bool {
        self.replaced.contains(&ri)
    }

    #[inline]
    pub(crate) fn self_mode(&self, ri: usize) -> SameAsSelfMode {
        self.self_mode
            .get(ri)
            .copied()
            .unwrap_or(SameAsSelfMode::None)
    }
}

#[inline]
fn var(s: Slot) -> Option<usize> {
    match s {
        Slot::Var(v) => Some(v),
        _ => None,
    }
}

fn is_not_equal_vars(b: &crate::engine::CBuiltin, x: usize, y: usize) -> bool {
    b.kind == BuiltinKind::NotEqual
        && b.args.len() == 2
        && ((b.args[0] == Slot::Var(x) && b.args[1] == Slot::Var(y))
            || (b.args[0] == Slot::Var(y) && b.args[1] == Slot::Var(x)))
}

fn has_not_equal_slots(r: &CRule, a: Slot, b: Slot) -> bool {
    r.builtins.iter().any(|bi| {
        bi.kind == BuiltinKind::NotEqual
            && bi.args.len() == 2
            && ((bi.args[0] == a && bi.args[1] == b) || (bi.args[0] == b && bi.args[1] == a))
    })
}

/// `(?x ?p ?y) -> (?p rdf:type rdf:Property)`
fn is_rdf1(r: &CRule, rdf_type: u64, rdf_property: u64) -> bool {
    if !r.builtins.is_empty() || r.atoms.len() != 1 || r.head.len() != 1 {
        return false;
    }
    let a = &r.atoms[0];
    let (Some(xs), Some(xp), Some(xo)) = (var(a.s), var(a.p), var(a.o)) else {
        return false;
    };
    if xs == xp || xp == xo || xs == xo {
        return false;
    }
    matches!(
        r.head[0],
        CHead::Triple(Slot::Var(hp), Slot::Const(ht), Slot::Const(ho))
            if hp == xp && ht == rdf_type && ho == rdf_property
    )
}

/// `(?p rdf:type owl:SymmetricProperty), (?x ?p ?y) [, notLiteral(?y)] -> (?y ?p ?x)`
fn is_prp_symp(r: &CRule, rdf_type: u64, sym_prop: u64) -> bool {
    let [CHead::Triple(hs, hp, ho)] = r.head.as_slice() else {
        return false;
    };
    if r.atoms.len() != 2 {
        return false;
    }
    let (guard_a, fact_a) =
        if r.atoms[0].p == Slot::Const(rdf_type) && r.atoms[0].o == Slot::Const(sym_prop) {
            (&r.atoms[0], &r.atoms[1])
        } else if r.atoms[1].p == Slot::Const(rdf_type) && r.atoms[1].o == Slot::Const(sym_prop) {
            (&r.atoms[1], &r.atoms[0])
        } else {
            return false;
        };
    let (Some(p), Some(x), Some(y)) = (var(guard_a.s), var(fact_a.s), var(fact_a.o)) else {
        return false;
    };
    if fact_a.p != Slot::Var(p) || *hs != Slot::Var(y) || *hp != Slot::Var(p) || *ho != Slot::Var(x)
    {
        return false;
    }
    r.builtins
        .iter()
        .all(|b| b.kind == BuiltinKind::NotLiteral && b.args.as_slice() == [Slot::Var(y)])
}

/// Whether variable `pv` is guaranteed never to bind to `owl:sameAs` in `r` given
/// `SameAsSchemaGuard` (via an explicit `notEqual(pv, sameAs)`, a schema-guarded body
/// atom, or a `listMember` builtin).
fn var_pred_excluded_from_same_as(
    r: &CRule,
    pv: usize,
    same_as: u64,
    guard: &SameAsSchemaGuard,
) -> bool {
    if has_not_equal_slots(r, Slot::Var(pv), Slot::Const(same_as)) {
        return true;
    }
    let atom_guards = r.atoms.iter().any(|g| {
        let Slot::Const(gp) = g.p else {
            return false;
        };
        if gp == same_as {
            return false;
        }
        if g.s == Slot::Var(pv) {
            if gp == guard.rdf_type {
                return matches!(g.o, Slot::Const(c) if !guard.allowed_types.contains(&c));
            }
            if gp == guard.sub_prop || gp == guard.eq_prop {
                return matches!(g.o, Slot::Const(c) if c != same_as)
                    || has_not_equal_slots(r, Slot::Var(pv), g.o);
            }
            // `SameAsSchemaGuard::is_custom` rejects `(sameAs, gp, _)` for all other `gp`.
            return true;
        }
        if g.o == Slot::Var(pv) {
            if gp == guard.sub_prop || gp == guard.eq_prop {
                return matches!(g.s, Slot::Const(c) if c != same_as)
                    || has_not_equal_slots(r, Slot::Var(pv), g.s);
            }
            // `SameAsSchemaGuard::is_custom` rejects `(_, gp, sameAs)` for all other `gp`.
            return true;
        }
        false
    });
    if atom_guards {
        return true;
    }
    r.builtins.iter().any(|b| {
        b.kind == BuiltinKind::ListMember && b.args.len() >= 2 && b.args[1] == Slot::Var(pv)
    })
}

/// Verify that every variable-predicate body atom in `r` cannot silently miss `owl:sameAs`
/// triples hidden from the base/derived scans.
fn rule_var_predicates_safe(
    r: &CRule,
    same_as: u64,
    guard: &SameAsSchemaGuard,
    rdf_property: u64,
    sym_prop: u64,
) -> bool {
    if is_rdf1(r, guard.rdf_type, rdf_property) || is_prp_symp(r, guard.rdf_type, sym_prop) {
        return true;
    }
    for a in &r.atoms {
        let pv = match a.p {
            Slot::Const(_) => continue,
            Slot::Any => return false,
            Slot::Var(pv) => pv,
        };
        if !var_pred_excluded_from_same_as(r, pv, same_as, guard) {
            return false;
        }
    }
    true
}

/// Verify that `r`'s `NotEqual` / `Equal` / `IsDType` / `NotDType` builtins are mutually
/// independent per equivalence class regardless of builtin textual order: no variable may
/// participate in >1 `NotEqual` builtin, >1 datatype builtin, or overlap across
/// `NotEqual`, `Equal`, and `IsDType`/`NotDType`.
fn rule_builtins_safe(r: &CRule) -> bool {
    let mut ne_vars: FxHashSet<usize> = FxHashSet::default();
    let mut equal_vars: FxHashSet<usize> = FxHashSet::default();
    let mut dtype_vars: FxHashSet<usize> = FxHashSet::default();
    for b in &r.builtins {
        match b.kind {
            BuiltinKind::NotEqual => {
                if b.args.len() != 2 || b.args[0] == b.args[1] {
                    return false;
                }
                for &s in &b.args {
                    if let Slot::Var(v) = s
                        && !ne_vars.insert(v)
                    {
                        return false;
                    }
                }
            }
            BuiltinKind::Equal => {
                for &s in &b.args {
                    if let Slot::Var(v) = s {
                        equal_vars.insert(v);
                    }
                }
            }
            BuiltinKind::IsDType | BuiltinKind::NotDType => {
                if b.args.len() >= 2
                    && let Slot::Var(v) = b.args[1]
                    && !dtype_vars.insert(v)
                {
                    return false;
                }
            }
            _ => {}
        }
    }
    // Order-independent cross-category overlap checks.
    for v in &dtype_vars {
        if equal_vars.contains(v) || ne_vars.contains(v) {
            return false;
        }
    }
    for v in &ne_vars {
        if equal_vars.contains(v) {
            return false;
        }
    }
    true
}

/// Classify how `r` can emit diagonal `(x, owl:sameAs, x)` triples. Returns `None` if `r`
/// has a mixed constant/variable `owl:sameAs` head, a variable diagonal head constrained by
/// a builtin filter, an unguarded variable-predicate head, or mixed ground+variable
/// `owl:sameAs` heads (triggering clean fallback to explicit evaluation).
fn rule_same_as_self_mode(
    r: &CRule,
    same_as: u64,
    guard: &SameAsSchemaGuard,
    sym_prop: u64,
) -> Option<SameAsSelfMode> {
    let is_symp = is_prp_symp(r, guard.rdf_type, sym_prop);
    let var_constrained_by_builtin = |v: usize| -> bool {
        r.builtins.iter().any(|b| {
            !matches!(b.kind, BuiltinKind::IsLiteral | BuiltinKind::NotLiteral)
                && b.args.contains(&Slot::Var(v))
        })
    };
    let mut mode = SameAsSelfMode::None;
    for h in &r.head {
        let CHead::Triple(hs, hp, ho) = *h else {
            continue;
        };
        match hp {
            Slot::Const(p) if p != same_as => continue,
            Slot::Const(_) => {}
            Slot::Var(pv) => {
                if is_symp || var_pred_excluded_from_same_as(r, pv, same_as, guard) {
                    continue;
                }
                return None;
            }
            Slot::Any => return None,
        }
        if has_not_equal_slots(r, hs, ho) {
            continue;
        }
        let head_mode = match (hs, ho) {
            (Slot::Const(a), Slot::Const(b)) if a == b => SameAsSelfMode::Exact,
            (Slot::Const(_), Slot::Const(_)) => SameAsSelfMode::None,
            (Slot::Var(vs), Slot::Var(vo)) => {
                if var_constrained_by_builtin(vs) || var_constrained_by_builtin(vo) {
                    return None;
                }
                SameAsSelfMode::Class
            }
            // Mixed `(Const, Var)` / `(Var, Const)` or `Slot::Any` endpoint: fall back so
            // exact diagonal endpoints are preserved without widening to the entire class.
            _ => return None,
        };
        if head_mode == SameAsSelfMode::None {
            continue;
        }
        if mode != SameAsSelfMode::None && mode != head_mode {
            return None;
        }
        mode = head_mode;
    }
    Some(mode)
}

/// `(?x sameAs ?y) [, notEqual(?x, ?y)] -> (?y sameAs ?x)`
fn is_eq_sym(r: &CRule, same_as: u64) -> bool {
    let [CHead::Triple(hs, Slot::Const(hp), ho)] = r.head.as_slice() else {
        return false;
    };
    if *hp != same_as {
        return false;
    }
    let [a] = r.atoms.as_slice() else {
        return false;
    };
    let (Some(x), Some(y)) = (var(a.s), var(a.o)) else {
        return false;
    };
    if x == y
        || a.p != Slot::Const(same_as)
        || *hs != Slot::Var(y)
        || *ho != Slot::Var(x)
        || r.nvars != 2
    {
        return false;
    }
    match r.builtins.as_slice() {
        [] => true,
        [b] => is_not_equal_vars(b, x, y),
        _ => false,
    }
}

/// `(?x sameAs ?y), (?y sameAs ?z) [, notEqual(?x, ?z)] -> (?x sameAs ?z)`
fn match_eq_trans(r: &CRule, same_as: u64) -> Option<bool> {
    let [CHead::Triple(hs, Slot::Const(hp), ho)] = r.head.as_slice() else {
        return None;
    };
    if *hp != same_as || r.nvars != 3 {
        return None;
    }
    let (x, z) = (var(*hs)?, var(*ho)?);
    if x == z {
        return None;
    }
    let [a, b] = r.atoms.as_slice() else {
        return None;
    };
    if a.p != Slot::Const(same_as) || b.p != Slot::Const(same_as) {
        return None;
    }
    let chain = |u: &Atom, v: &Atom| -> Option<usize> {
        let (s1, o1, s2, o2) = (var(u.s)?, var(u.o)?, var(v.s)?, var(v.o)?);
        (s1 == x && o2 == z && o1 == s2 && o1 != x && o1 != z).then_some(o1)
    };
    chain(a, b).or_else(|| chain(b, a))?;
    match r.builtins.as_slice() {
        [] => Some(false),
        [bi] if is_not_equal_vars(bi, x, z) => Some(true),
        _ => None,
    }
}

/// `(?v sameAs ?v2), notEqual(?v, ?v2), (?s ?p ?o) [, notEqual(?p, sameAs)] -> head`
/// where `pos` is 0 (`eq-rep-s`), 1 (`eq-rep-p`), or 2 (`eq-rep-o`).
/// Returns `Some(skips_same_as)` indicating whether `notEqual(?p, owl:sameAs)` is present.
fn match_eq_rep(r: &CRule, same_as: u64, pos: usize) -> Option<bool> {
    let [CHead::Triple(hs, hp, ho)] = r.head.as_slice() else {
        return None;
    };
    if r.atoms.len() != 2 || r.nvars != 4 {
        return None;
    }
    let (eq_atom, fact_atom) = if r.atoms[0].p == Slot::Const(same_as) {
        (&r.atoms[0], &r.atoms[1])
    } else if r.atoms[1].p == Slot::Const(same_as) {
        (&r.atoms[1], &r.atoms[0])
    } else {
        return None;
    };
    let (Some(v), Some(v2)) = (var(eq_atom.s), var(eq_atom.o)) else {
        return None;
    };
    let (Some(fs), Some(fp), Some(fo)) = (var(fact_atom.s), var(fact_atom.p), var(fact_atom.o))
    else {
        return None;
    };
    let fvars = [fs, fp, fo];
    if fvars[0] == fvars[1] || fvars[1] == fvars[2] || fvars[0] == fvars[2] {
        return None;
    }
    if fvars[pos] != v || fvars.contains(&v2) {
        return None;
    }
    let mut expected_head = [Slot::Var(fs), Slot::Var(fp), Slot::Var(fo)];
    expected_head[pos] = Slot::Var(v2);
    if [*hs, *hp, *ho] != expected_head {
        return None;
    }
    // Builtins: must allow optional `notEqual(v, v2)` and optional `notEqual(fp, same_as)`.
    let mut skips_same_as = false;
    for b in &r.builtins {
        if is_not_equal_vars(b, v, v2) {
            continue;
        }
        let skips = b.kind == BuiltinKind::NotEqual
            && b.args.len() == 2
            && ((b.args[0] == Slot::Var(fp) && b.args[1] == Slot::Const(same_as))
                || (b.args[1] == Slot::Var(fp) && b.args[0] == Slot::Const(same_as)));
        if skips {
            skips_same_as = true;
            continue;
        }
        return None;
    }
    Some(skips_same_as)
}

/// `(?x sameAs ?y), notEqual(?x, ?y), (?x P O) -> (?x H ?y)`
/// (matches `eq-class` and `eq-prop`).
fn match_unary_eq(r: &CRule, same_as: u64) -> Option<UnaryEqRule> {
    let [CHead::Triple(hs, Slot::Const(head_p), ho)] = r.head.as_slice() else {
        return None;
    };
    if *head_p == same_as || r.atoms.len() != 2 || r.nvars != 2 {
        return None;
    }
    let (eq_atom, guard_atom) = if r.atoms[0].p == Slot::Const(same_as) {
        (&r.atoms[0], &r.atoms[1])
    } else if r.atoms[1].p == Slot::Const(same_as) {
        (&r.atoms[1], &r.atoms[0])
    } else {
        return None;
    };
    let (x, y) = (var(eq_atom.s)?, var(eq_atom.o)?);
    if x == y || *hs != Slot::Var(x) || *ho != Slot::Var(y) {
        return None;
    }
    let (Slot::Const(guard_p), Slot::Const(guard_o)) = (guard_atom.p, guard_atom.o) else {
        return None;
    };
    if guard_atom.s != Slot::Var(x) && guard_atom.s != Slot::Var(y) {
        return None;
    }
    // Require the `notEqual(?x, ?y)` guard so unfiltered rules that can fire on asserted
    // singleton diagonals `(solo, owl:sameAs, solo)` are never intercepted.
    match r.builtins.as_slice() {
        [b] if is_not_equal_vars(b, x, y) => {}
        _ => return None,
    }
    Some(UnaryEqRule {
        guard_p,
        guard_o,
        head_p: *head_p,
    })
}

/// Whether `r` has a `notEqual` builtin whose firing when both sides share a canonical
/// representative (for a plural equivalence class) could derive a non-trivial canonical
/// triple.
fn is_plural_sensitive(r: &CRule, same_as: u64) -> bool {
    let has_ne = r.builtins.iter().any(|b| {
        b.kind == BuiltinKind::NotEqual
            && b.args.len() == 2
            && b.args[0] != b.args[1]
            && (matches!(b.args[0], Slot::Var(_)) || matches!(b.args[1], Slot::Var(_)))
    });
    if !has_ne {
        return false;
    }
    // Rules whose only head is `owl:sameAs` with `notEqual` on the head endpoints are
    // trivially no-ops when the two head terms already share the same canonical root.
    if r.head.iter().all(|h| {
        matches!(h, CHead::Triple(hs, Slot::Const(p), ho) if *p == same_as && has_not_equal_slots(r, *hs, *ho))
    }) {
        return false;
    }
    true
}

/// A blank representative can acquire its first named alias during a
/// merge, just as a datatype variable can acquire a matching datatype.
fn is_member_sensitive(r: &CRule) -> bool {
    r.builtins.iter().any(|b| {
        b.kind == BuiltinKind::SwrlNamed
            || (matches!(b.kind, BuiltinKind::IsDType | BuiltinKind::NotDType)
                && b.args.len() >= 2
                && matches!(b.args[1], Slot::Var(_)))
    })
}

/// Verify whether merging `x` and `y` is safe under canonical `sameAs` compression.
/// Returns `Some(reason)` if the run must fall back to un-compressed evaluation.
pub(crate) fn unsafe_merge_reason(
    x: u64,
    y: u64,
    same_as: u64,
    terms: &Terms,
    list_ids: Option<[u64; 3]>,
) -> Option<&'static str> {
    if x == same_as || y == same_as {
        return Some("owl:sameAs itself is equated to another term");
    }
    if terms.kind(x) == Kind::Literal || terms.kind(y) == Kind::Literal {
        return Some("literal term in owl:sameAs equivalence class");
    }
    if let Some(ids) = list_ids
        && (ids.contains(&x) || ids.contains(&y))
    {
        return Some("RDF list vocabulary term in owl:sameAs equivalence class");
    }
    None
}

/// Precomputed vocabulary IDs used to check whether any base or derived triple
/// introduces a non-standard schema axiom on `owl:sameAs` (such as `rdfs:domain`,
/// `rdfs:range`, `owl:inverseOf`, `owl:onProperty`, or a non-reflexive
/// `rdfs:subPropertyOf` / `owl:equivalentProperty`).
#[derive(Clone, Copy, Debug)]
pub(crate) struct SameAsSchemaGuard {
    same_as: u64,
    rdf_type: u64,
    sub_prop: u64,
    eq_prop: u64,
    allowed_types: [u64; 5],
}

impl SameAsSchemaGuard {
    pub(crate) fn new(same_as: u64, terms: &Terms) -> Result<Self, BudgetFailure> {
        Ok(Self {
            same_as,
            rdf_type: terms.id_for(&Term::NamedNode(rdf::TYPE.into_owned()))?,
            sub_prop: terms.id_for(&Term::NamedNode(
                oxrdf::vocab::rdfs::SUB_PROPERTY_OF.into_owned(),
            ))?,
            eq_prop: terms.id_for(&Term::NamedNode(oxrdf::NamedNode::new_unchecked(
                "http://www.w3.org/2002/07/owl#equivalentProperty",
            )))?,
            allowed_types: [
                terms.id_for(&Term::NamedNode(oxrdf::NamedNode::new_unchecked(
                    "http://www.w3.org/2002/07/owl#SymmetricProperty",
                )))?,
                terms.id_for(&Term::NamedNode(oxrdf::NamedNode::new_unchecked(
                    "http://www.w3.org/2002/07/owl#ObjectProperty",
                )))?,
                terms.id_for(&Term::NamedNode(rdf::PROPERTY.into_owned()))?,
                terms.id_for(&Term::NamedNode(oxrdf::vocab::rdfs::RESOURCE.into_owned()))?,
                terms.id_for(&Term::NamedNode(oxrdf::NamedNode::new_unchecked(
                    "http://www.w3.org/2002/07/owl#Thing",
                )))?,
            ],
        })
    }

    /// Returns `true` if `t` (with `t[1] != same_as`) attaches a non-standard schema
    /// axiom to `owl:sameAs`.
    #[inline]
    pub(crate) fn is_custom(&self, t: &Triple) -> bool {
        if t[0] == self.same_as {
            if t[1] == self.rdf_type {
                return !self.allowed_types.contains(&t[2]);
            }
            if t[1] == self.sub_prop || t[1] == self.eq_prop {
                return t[2] != self.same_as;
            }
            return true;
        }
        if t[2] == self.same_as {
            return !((t[1] == self.sub_prop || t[1] == self.eq_prop) && t[0] == self.same_as);
        }
        false
    }

    /// Verify that `base` has no non-standard schema axioms on `owl:sameAs`, metering raw
    /// store rows so cancellation and deadlines are checked even across rows discarded by
    /// input-graph filtering or skipped `(owl:sameAs, owl:sameAs, _)` edges.
    pub(crate) fn base_has_custom(
        &self,
        base: &crate::facts::Base,
        check_stop: &mut dyn FnMut() -> anyhow::Result<()>,
    ) -> anyhow::Result<bool> {
        check_stop()?;
        let mut custom = false;
        base.for_each_metered(Some(self.same_as), None, None, &mut |_| check_stop(), |t| {
            if t[1] != self.same_as && self.is_custom(&t) {
                custom = true;
                return false;
            }
            true
        })?;
        if custom {
            return Ok(true);
        }
        check_stop()?;
        base.for_each_metered(None, None, Some(self.same_as), &mut |_| check_stop(), |t| {
            if t[1] != self.same_as && self.is_custom(&t) {
                custom = true;
                return false;
            }
            true
        })?;
        Ok(custom)
    }
}

// ====================================================== streaming expansion ===

#[inline]
fn try_base_contains(
    base: Option<&crate::facts::Base>,
    memo: &mut crate::facts::Memo,
    t: &Triple,
) -> anyhow::Result<bool> {
    let Some(b) = base else {
        return Ok(false);
    };
    if t.iter()
        .any(|&x| sparkles_core::id::Id(x).tag() == sparkles_core::id::Tag::Local)
    {
        return Ok(false);
    }
    b.contains_with(memo, t)
}

/// Decode `t` via [`Terms::term_admitted`] and append it to `out`, charging both vector
/// capacity growth and decoded `Term` bytes to `out_held` before allocation.
///
/// Returns `Ok(true)` if a valid RDF triple was decoded and appended, or `Ok(false)` if
/// `t` is not a valid RDF triple or could not be decoded.
pub(crate) fn push_decoded_triple_charged(
    terms: &Terms,
    budget: &Arc<Budget>,
    out: &mut Vec<oxrdf::Triple>,
    out_held: &mut Held,
    t: Triple,
) -> anyhow::Result<bool> {
    let (Some(s), mut s_held) = terms.term_admitted(t[0], budget)? else {
        return Ok(false);
    };
    let (Some(Term::NamedNode(p)), mut p_held) = terms.term_admitted(t[1], budget)? else {
        return Ok(false);
    };
    let (Some(o), mut o_held) = terms.term_admitted(t[2], budget)? else {
        return Ok(false);
    };
    let s = match s {
        Term::NamedNode(n) => oxrdf::NamedOrBlankNode::NamedNode(n),
        Term::BlankNode(b) => oxrdf::NamedOrBlankNode::BlankNode(b),
        Term::Literal(_) | Term::Triple(_) => return Ok(false),
    };
    let triple = oxrdf::Triple::new(s, p, o);
    if out.len() == out.capacity() {
        let old = out.capacity();
        let new = (old * 2).max(4);
        let new_bytes = new
            .checked_mul(size_of::<oxrdf::Triple>())
            .ok_or_else(|| budget.overflow())?;
        out_held.try_grow(new_bytes)?;
        out.reserve_exact(new - out.len());
        let actual = out
            .capacity()
            .checked_mul(size_of::<oxrdf::Triple>())
            .ok_or_else(|| budget.overflow())?;
        if actual > new_bytes {
            out_held.try_grow(actual - new_bytes)?;
        }
        out_held.shrink(old * size_of::<oxrdf::Triple>());
    }
    let target = crate::contract::triple_approx_bytes(&triple);
    let before = out_held.bytes();
    out_held.try_merge(&mut s_held)?;
    out_held.try_merge(&mut p_held)?;
    out_held.try_merge(&mut o_held)?;
    let merged = out_held.bytes() - before;
    if target > merged {
        out_held.try_grow(target - merged)?;
    } else if merged > target {
        out_held.shrink(merged - target);
    }
    out.push(triple);
    Ok(true)
}

/// Stream every non-component derived triple (excluding asserted base facts, internal
/// declared relation rows, and predicates owned by compact symmetric+transitive
/// components) from `g`, expanding `owl:sameAs` equivalence classes on the fly with
/// `O(1)` extra memory and zero deduplication hash tables.
///
/// Returns `(emitted_count, completed_without_early_stop)`.
pub(crate) fn stream_non_component_derived_ids(
    g: &crate::graph::Graph,
    cancel: Option<&std::sync::atomic::AtomicBool>,
    mut sink: impl FnMut(Triple) -> anyhow::Result<bool>,
) -> anyhow::Result<(u64, bool)> {
    let is_cancelled = || cancel.is_some_and(|c| c.load(std::sync::atomic::Ordering::Relaxed));
    if is_cancelled() {
        anyhow::bail!("reasoning cancelled");
    }
    let comps = g.components().filter(|c| !c.is_empty());
    let owned_by_comp = |p: u64| comps.is_some_and(|c| c.owns_predicate(p));
    let mut count = 0u64;
    let mut ticks = 0usize;
    let mut check_cancel = || -> anyhow::Result<()> {
        ticks += 1;
        if ticks & 0x3FF == 0 && is_cancelled() {
            anyhow::bail!("reasoning cancelled");
        }
        Ok(())
    };

    let Some(eq) = g.equiv().filter(|e| !e.is_empty()) else {
        let mut stopped = false;
        for t in g.live_facts() {
            check_cancel()?;
            if crate::ir::lower::is_key(t[1]) || owned_by_comp(t[1]) {
                continue;
            }
            count += 1;
            if !sink(t)? {
                stopped = true;
                break;
            }
        }
        if is_cancelled() {
            anyhow::bail!("reasoning cancelled");
        }
        return Ok((count, !stopped));
    };

    let same_as = eq.same_as_id();
    let base = g.base();
    let mut memo = crate::facts::Memo::default();
    let mut stopped = false;

    // Stream 1: live canonical derived triples in `g` (non-`sameAs`, non-relation, non-component).
    for t in g.live_facts() {
        check_cancel()?;
        let [cs, cp, co] = t;
        if crate::ir::lower::is_key(cp) || cp == same_as || owned_by_comp(cp) {
            continue;
        }
        let ss = eq.members(cs).unwrap_or(std::slice::from_ref(&cs));
        let ps = eq.members(cp).unwrap_or(std::slice::from_ref(&cp));
        let os = eq.members(co).unwrap_or(std::slice::from_ref(&co));
        if ss.len() == 1 && ps.len() == 1 && os.len() == 1 {
            count += 1;
            if !sink(t)? {
                stopped = true;
                break;
            }
            continue;
        }
        'expand1: for &s in ss {
            for &p in ps {
                for &o in os {
                    check_cancel()?;
                    let cand = [s, p, o];
                    if cand != t && try_base_contains(base, &mut memo, &cand)? {
                        continue;
                    }
                    count += 1;
                    if !sink(cand)? {
                        stopped = true;
                        break 'expand1;
                    }
                }
            }
        }
        if stopped {
            break;
        }
    }

    // Stream 2: canonical base triples touching at least one plural root (not in `g`).
    let (roots, _roots_held) = eq.try_sorted_roots(g.budget())?;
    if !stopped
        && !roots.is_empty()
        && let Some(b) = base
    {
        let mut emit_base_canon = |t: Triple| -> anyhow::Result<bool> {
            let [cs, cp, co] = t;
            let ss = eq.members(cs).unwrap_or(std::slice::from_ref(&cs));
            let ps = eq.members(cp).unwrap_or(std::slice::from_ref(&cp));
            let os = eq.members(co).unwrap_or(std::slice::from_ref(&co));
            for &s in ss {
                for &p in ps {
                    for &o in os {
                        check_cancel()?;
                        let cand = [s, p, o];
                        if cand == t || try_base_contains(Some(b), &mut memo, &cand)? {
                            continue;
                        }
                        count += 1;
                        if !sink(cand)? {
                            return Ok(false);
                        }
                    }
                }
            }
            Ok(true)
        };

        let mut scan_memo = crate::facts::Memo::default();
        'roots: for &r in &roots {
            if is_cancelled() {
                anyhow::bail!("reasoning cancelled");
            }
            // Tie-break across (s, p, o) guarantees every canonical base triple with >= 1
            // plural root is visited exactly once without a deduplication set.
            let scans = [
                (Some(r), None, None, 0u8),
                (None, Some(r), None, 1u8),
                (None, None, Some(r), 2u8),
            ];
            for (s, p, o, pass) in scans {
                let mut err: Option<anyhow::Error> = None;
                let mut meter = |_| -> anyhow::Result<()> {
                    if is_cancelled() {
                        anyhow::bail!("reasoning cancelled");
                    }
                    Ok(())
                };
                b.for_each_with_metered(&mut scan_memo, s, p, o, &mut meter, |t| {
                    let [cs, cp, co] = t;
                    if cp == same_as || owned_by_comp(cp) {
                        return true;
                    }
                    let keep = match pass {
                        0 => eq.is_rep(cp) && eq.is_rep(co),
                        1 => !eq.is_plural_root(cs) && eq.is_rep(cs) && eq.is_rep(co),
                        _ => {
                            !eq.is_plural_root(cs)
                                && !eq.is_plural_root(cp)
                                && eq.is_rep(cs)
                                && eq.is_rep(cp)
                        }
                    };
                    if !keep || g.position(&t).is_some() {
                        return true;
                    }
                    match emit_base_canon(t) {
                        Ok(true) => true,
                        Ok(false) => {
                            stopped = true;
                            false
                        }
                        Err(e) => {
                            err = Some(e);
                            false
                        }
                    }
                })?;
                if let Some(e) = err {
                    return Err(e);
                }
                if stopped {
                    break 'roots;
                }
            }
        }
        b.add_scans(scan_memo.scans);
    }

    // Stream 3: `owl:sameAs` equivalence classes and rule-derived diagonal self-pairs.
    if !stopped {
        let irr = eq.irreflexive();
        'same: for &r in &roots {
            let Some(members) = eq.members(r) else {
                continue;
            };
            for &x in members {
                for &y in members {
                    if irr && x == y {
                        continue;
                    }
                    check_cancel()?;
                    let cand = [x, same_as, y];
                    if try_base_contains(base, &mut memo, &cand)? {
                        continue;
                    }
                    count += 1;
                    if !sink(cand)? {
                        stopped = true;
                        break 'same;
                    }
                }
            }
        }
        if !stopped {
            let (extra_selfs, _selfs_held) =
                eq.try_extra_derived_selfs(g.budget(), &is_cancelled)?;
            for x in extra_selfs {
                check_cancel()?;
                let cand = [x, same_as, x];
                if try_base_contains(base, &mut memo, &cand)? {
                    continue;
                }
                count += 1;
                if !sink(cand)? {
                    stopped = true;
                    break;
                }
            }
        }
    }

    if let Some(b) = base {
        b.add_scans(memo.scans);
    }
    if is_cancelled() {
        anyhow::bail!("reasoning cancelled");
    }
    Ok((count, !stopped))
}

/// Stream every derived triple (excluding asserted base facts and internal declared
/// relation rows) from `g`, expanding `owl:sameAs` equivalence classes and compact
/// symmetric+transitive predicate components on the fly with bounded memory and zero
/// per-pair deduplication hash tables.
///
/// The callback returns `Ok(true)` to continue or `Ok(false)` to stop early.
/// Returns the number of emitted derived triples.
pub(crate) fn stream_derived_ids(
    g: &crate::graph::Graph,
    cancel: Option<&std::sync::atomic::AtomicBool>,
    mut sink: impl FnMut(Triple) -> anyhow::Result<bool>,
) -> anyhow::Result<u64> {
    let (mut count, completed) = stream_non_component_derived_ids(g, cancel, &mut sink)?;
    if completed
        && let Some(comps) = g.components()
        && !comps.is_empty()
    {
        let (preds, _preds_held) = comps.try_admitted_predicates(g.budget())?;
        for p in preds {
            let Some(comp) = comps.get(p) else {
                continue;
            };
            let (n, cont) = comp.stream_derived_ids(g.base(), g.budget(), cancel, &mut sink)?;
            count = count.saturating_add(n);
            if !cont {
                break;
            }
        }
    }
    Ok(count)
}

#[derive(Clone, Copy, Debug)]
struct ClassCounts {
    total: u128,
    valid_s: u128,
    valid_p: u128,
    valid_o: u128,
    valid_so: u128,
}

/// Compute exact raw and valid-RDF derived triple counts in checked `u128` without
/// enumerating `owl:sameAs` cliques or expanding compact symmetric+transitive predicate
/// components.
pub(crate) fn exact_derived_counts(
    g: &crate::graph::Graph,
    terms: &Terms,
    cancel: Option<&std::sync::atomic::AtomicBool>,
) -> anyhow::Result<crate::predicate_components::DerivedCounts> {
    let is_cancelled = || cancel.is_some_and(|c| c.load(std::sync::atomic::Ordering::Relaxed));
    if is_cancelled() {
        anyhow::bail!("reasoning cancelled");
    }
    let comps = g.components().filter(|c| !c.is_empty());
    let owned_by_comp = |p: u64| comps.is_some_and(|c| c.owns_predicate(p));

    let (mut raw, mut valid_rdf) = if let Some(eq) = g.equiv().filter(|e| !e.is_empty()) {
        let same_as = eq.same_as_id();
        let irr = eq.irreflexive();
        let base = g.base();
        let mut ticks = 0usize;
        let mut check_cancel = || -> anyhow::Result<()> {
            ticks += 1;
            if ticks & 0xFFF == 0 && is_cancelled() {
                anyhow::bail!("reasoning cancelled");
            }
            Ok(())
        };

        // Precompute per-plural-class member counts by RDF position validity once in O(|plural|).
        let class_cap = crate::budget::table_capacity(eq.classes.len());
        let cc_bytes = table_bytes(class_cap, size_of::<(u64, ClassCounts)>());
        let _cc_held = Held::try_new(g.budget(), cc_bytes)?;
        let mut class_counts: FxHashMap<u64, ClassCounts> =
            FxHashMap::with_capacity_and_hasher(eq.classes.len(), Default::default());
        for (&r, members) in &eq.classes {
            let mut valid_s = 0u128;
            let mut valid_p = 0u128;
            let mut valid_o = 0u128;
            let mut valid_so = 0u128;
            for &m in members {
                check_cancel()?;
                let k = terms.kind(m);
                let vs = matches!(k, Kind::Iri | Kind::BNode);
                let vp = k == Kind::Iri;
                let vo = k != Kind::Other;
                if vs {
                    valid_s += 1;
                }
                if vp {
                    valid_p += 1;
                }
                if vo {
                    valid_o += 1;
                }
                if vs && vo {
                    valid_so += 1;
                }
            }
            class_counts.insert(
                r,
                ClassCounts {
                    total: members.len() as u128,
                    valid_s,
                    valid_p,
                    valid_o,
                    valid_so,
                },
            );
        }

        let term_counts = |x: u64| -> ClassCounts {
            if let Some(&c) = class_counts.get(&x) {
                return c;
            }
            let k = terms.kind(x);
            let vs = u128::from(matches!(k, Kind::Iri | Kind::BNode));
            let vp = u128::from(k == Kind::Iri);
            let vo = u128::from(k != Kind::Other);
            let vso = u128::from(matches!(k, Kind::Iri | Kind::BNode) && k != Kind::Other);
            ClassCounts {
                total: 1,
                valid_s: vs,
                valid_p: vp,
                valid_o: vo,
                valid_so: vso,
            }
        };

        let add_product =
            |add_raw: &mut u128, add_valid: &mut u128, ct: Triple| -> anyhow::Result<()> {
                let cs = term_counts(ct[0]);
                let cp = term_counts(ct[1]);
                let co = term_counts(ct[2]);
                let raw_p = cs
                    .total
                    .checked_mul(cp.total)
                    .and_then(|n| n.checked_mul(co.total))
                    .ok_or_else(|| anyhow::anyhow!("derived count overflow"))?;
                let valid_p = cs
                    .valid_s
                    .checked_mul(cp.valid_p)
                    .and_then(|n| n.checked_mul(co.valid_o))
                    .ok_or_else(|| anyhow::anyhow!("derived count overflow"))?;
                *add_raw = add_raw
                    .checked_add(raw_p)
                    .ok_or_else(|| anyhow::anyhow!("derived count overflow"))?;
                *add_valid = add_valid
                    .checked_add(valid_p)
                    .ok_or_else(|| anyhow::anyhow!("derived count overflow"))?;
                Ok(())
            };

        let mut add_raw = 0u128;
        let mut add_valid = 0u128;
        let mut sub_raw = 0u128;
        let mut sub_valid = 0u128;

        // Stream 1: arithmetic Cartesian product over live canonical derived triples.
        for t in g.live_facts() {
            check_cancel()?;
            let cp = t[1];
            if crate::ir::lower::is_key(cp) || cp == same_as || owned_by_comp(cp) {
                continue;
            }
            add_product(&mut add_raw, &mut add_valid, t)?;
        }

        // Stream 3 (plural classes): arithmetic clique totals Σ k*(k-1) or Σ k^2.
        let same_as_valid_p = terms.kind(same_as) == Kind::Iri;
        for c in class_counts.values() {
            check_cancel()?;
            let raw_pairs = if irr {
                c.total.checked_mul(c.total.saturating_sub(1))
            } else {
                c.total.checked_mul(c.total)
            }
            .ok_or_else(|| anyhow::anyhow!("derived count overflow"))?;
            let valid_pairs = if !same_as_valid_p {
                0
            } else if irr {
                c.valid_s
                    .checked_mul(c.valid_o)
                    .and_then(|n| n.checked_sub(c.valid_so))
                    .ok_or_else(|| anyhow::anyhow!("derived count overflow"))?
            } else {
                c.valid_s
                    .checked_mul(c.valid_o)
                    .ok_or_else(|| anyhow::anyhow!("derived count overflow"))?
            };
            add_raw = add_raw
                .checked_add(raw_pairs)
                .ok_or_else(|| anyhow::anyhow!("derived count overflow"))?;
            add_valid = add_valid
                .checked_add(valid_pairs)
                .ok_or_else(|| anyhow::anyhow!("derived count overflow"))?;
        }

        // Stream 2 additions + base subtractions for Streams 1, 2, and 3 plural classes,
        // scanning distinct base assertions once (linear scan when plural membership is large,
        // or tie-broken per-member scan when the store is much larger than plural membership).
        if !class_counts.is_empty()
            && let Some(b) = base
        {
            let mut scan_memo = crate::facts::Memo::default();
            let mut probe_memo = crate::facts::Memo::default();
            let mut meter = |_| -> anyhow::Result<()> {
                if is_cancelled() {
                    anyhow::bail!("reasoning cancelled");
                }
                Ok(())
            };
            let handle_same_as_base =
                |b_t: Triple, sub_raw: &mut u128, sub_valid: &mut u128| -> anyhow::Result<()> {
                    let [x, _, y] = b_t;
                    if eq.is_plural(x) && eq.rep(x) == eq.rep(y) && !(irr && x == y) {
                        *sub_raw = sub_raw
                            .checked_add(1)
                            .ok_or_else(|| anyhow::anyhow!("derived count overflow"))?;
                        if terms.valid(&b_t) {
                            *sub_valid = sub_valid
                                .checked_add(1)
                                .ok_or_else(|| anyhow::anyhow!("derived count overflow"))?;
                        }
                    }
                    Ok(())
                };
            let mut handle_non_same_as_base = |b_t: Triple,
                                               add_raw: &mut u128,
                                               add_valid: &mut u128,
                                               sub_raw: &mut u128,
                                               sub_valid: &mut u128|
             -> anyhow::Result<()> {
                let ct = eq.canonical(b_t);
                if ct[1] == same_as || owned_by_comp(ct[1]) {
                    return Ok(());
                }
                let subtract = if b_t == ct && g.position(&ct).is_none() {
                    add_product(add_raw, add_valid, ct)?;
                    true
                } else if g.position(&ct).is_some() {
                    b_t != ct
                } else {
                    try_base_contains(Some(b), &mut probe_memo, &ct)?
                };
                if subtract {
                    *sub_raw = sub_raw
                        .checked_add(1)
                        .ok_or_else(|| anyhow::anyhow!("derived count overflow"))?;
                    if terms.valid(&b_t) {
                        *sub_valid = sub_valid
                            .checked_add(1)
                            .ok_or_else(|| anyhow::anyhow!("derived count overflow"))?;
                    }
                }
                Ok(())
            };

            if eq.member_count().saturating_mul(8) >= b.len() as usize {
                let mut err: Option<anyhow::Error> = None;
                b.for_each_with_metered(&mut scan_memo, None, None, None, &mut meter, |b_t| {
                    let res = if b_t[1] == same_as {
                        handle_same_as_base(b_t, &mut sub_raw, &mut sub_valid)
                    } else if !owned_by_comp(b_t[1])
                        && (eq.is_plural(b_t[0]) || eq.is_plural(b_t[1]) || eq.is_plural(b_t[2]))
                    {
                        handle_non_same_as_base(
                            b_t,
                            &mut add_raw,
                            &mut add_valid,
                            &mut sub_raw,
                            &mut sub_valid,
                        )
                    } else {
                        Ok(())
                    };
                    if let Err(e) = res {
                        err = Some(e);
                        return false;
                    }
                    true
                })?;
                if let Some(e) = err {
                    return Err(e);
                }
            } else {
                let mut err: Option<anyhow::Error> = None;
                b.for_each_with_metered(
                    &mut scan_memo,
                    None,
                    Some(same_as),
                    None,
                    &mut meter,
                    |b_t| {
                        if let Err(e) = handle_same_as_base(b_t, &mut sub_raw, &mut sub_valid) {
                            err = Some(e);
                            return false;
                        }
                        true
                    },
                )?;
                if let Some(e) = err {
                    return Err(e);
                }
                for members in eq.classes.values() {
                    for &m in members {
                        if is_cancelled() {
                            anyhow::bail!("reasoning cancelled");
                        }
                        let scans = [
                            (Some(m), None, None, 0u8),
                            (None, Some(m), None, 1u8),
                            (None, None, Some(m), 2u8),
                        ];
                        for (s, p, o, pass) in scans {
                            b.for_each_with_metered(&mut scan_memo, s, p, o, &mut meter, |b_t| {
                                if b_t[1] == same_as || owned_by_comp(b_t[1]) {
                                    return true;
                                }
                                let keep = match pass {
                                    0 => true,
                                    1 => !eq.is_plural(b_t[0]),
                                    _ => !eq.is_plural(b_t[0]) && !eq.is_plural(b_t[1]),
                                };
                                if !keep {
                                    return true;
                                }
                                if let Err(e) = handle_non_same_as_base(
                                    b_t,
                                    &mut add_raw,
                                    &mut add_valid,
                                    &mut sub_raw,
                                    &mut sub_valid,
                                ) {
                                    err = Some(e);
                                    return false;
                                }
                                true
                            })?;
                            if let Some(e) = err {
                                return Err(e);
                            }
                        }
                    }
                }
            }
            b.add_scans(scan_memo.scans + probe_memo.scans);
        }

        // Stream 3 (rule-derived diagonal self-pairs, O(N)).
        let (extra_selfs, _selfs_held) = eq.try_extra_derived_selfs(g.budget(), &is_cancelled)?;
        let mut self_memo = crate::facts::Memo::default();
        for x in extra_selfs {
            check_cancel()?;
            let cand = [x, same_as, x];
            if try_base_contains(base, &mut self_memo, &cand)? {
                continue;
            }
            add_raw = add_raw
                .checked_add(1)
                .ok_or_else(|| anyhow::anyhow!("derived count overflow"))?;
            if terms.valid(&cand) {
                add_valid = add_valid
                    .checked_add(1)
                    .ok_or_else(|| anyhow::anyhow!("derived count overflow"))?;
            }
        }
        if let Some(b) = base {
            b.add_scans(self_memo.scans);
        }

        let raw = add_raw
            .checked_sub(sub_raw)
            .ok_or_else(|| anyhow::anyhow!("derived count underflow"))?;
        let valid_rdf = add_valid
            .checked_sub(sub_valid)
            .ok_or_else(|| anyhow::anyhow!("valid derived count underflow"))?;
        (raw, valid_rdf)
    } else {
        let mut raw = 0u128;
        let mut valid_rdf = 0u128;
        let mut ticks = 0usize;
        for t in g.live_facts() {
            ticks += 1;
            if ticks & 0xFFF == 0 && is_cancelled() {
                anyhow::bail!("reasoning cancelled");
            }
            if crate::ir::lower::is_key(t[1]) || owned_by_comp(t[1]) {
                continue;
            }
            raw = raw
                .checked_add(1)
                .ok_or_else(|| anyhow::anyhow!("derived count overflow"))?;
            if terms.valid(&t) {
                valid_rdf = valid_rdf
                    .checked_add(1)
                    .ok_or_else(|| anyhow::anyhow!("derived count overflow"))?;
            }
        }
        (raw, valid_rdf)
    };

    if let Some(comps) = comps {
        let comp_count = comps.exact_derived_count()?;
        // Strict ingress guard guarantees every component pair is valid RDF.
        raw = raw
            .checked_add(comp_count)
            .ok_or_else(|| anyhow::anyhow!("derived count overflow"))?;
        valid_rdf = valid_rdf
            .checked_add(comp_count)
            .ok_or_else(|| anyhow::anyhow!("derived count overflow"))?;
    }
    if is_cancelled() {
        anyhow::bail!("reasoning cancelled");
    }
    Ok(crate::predicate_components::DerivedCounts { raw, valid_rdf })
}

/// Fast lower-cost estimate of expanded derived facts from live canonical rows,
/// equivalence classes, and compact predicate components. Note that canonical base rows
/// touching plural roots can expand additional derived facts beyond this bound; cache
/// admission enforces the exact cap during streaming collection.
pub(crate) fn derived_count_upper_bound(g: &crate::graph::Graph) -> usize {
    let comp_add: usize = g
        .components()
        .and_then(|c| c.exact_derived_count().ok())
        .map_or(0, |n| usize::try_from(n).unwrap_or(usize::MAX));
    let Some(eq) = g.equiv().filter(|e| !e.is_empty()) else {
        return g.live().saturating_add(comp_add);
    };
    let mut total: usize = 0;
    for t in g.live_facts() {
        if crate::ir::lower::is_key(t[1]) || t[1] == eq.same_as_id() {
            continue;
        }
        let n = eq
            .class_size(t[0])
            .saturating_mul(eq.class_size(t[1]))
            .saturating_mul(eq.class_size(t[2]));
        total = total.saturating_add(n);
    }
    for members in eq.classes.values() {
        let k = members.len();
        let pairs = if eq.irreflexive() {
            k.saturating_mul(k.saturating_sub(1))
        } else {
            k.saturating_mul(k)
        };
        total = total.saturating_add(pairs);
    }
    total = total.saturating_add(eq.derived_self_exact.len());
    for &r in &eq.derived_self_classes {
        total = total.saturating_add(eq.class_size(r));
    }
    total.saturating_add(comp_add)
}

// ====================================================== CompressedClosure ====

const OWL_DIFFERENT_FROM: &str = "http://www.w3.org/2002/07/owl#differentFrom";
const OWL_ALL_DIFFERENT: &str = "http://www.w3.org/2002/07/owl#AllDifferent";
const OWL_MEMBERS: &str = "http://www.w3.org/2002/07/owl#members";
const OWL_DISTINCT_MEMBERS: &str = "http://www.w3.org/2002/07/owl#distinctMembers";

/// An `owl:sameAs`-related inconsistency detected directly over the compressed Union-Find
/// equivalence classes without materializing quadratic `owl:sameAs` cliques.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SameAsConflict {
    /// `eq-diff1`: `?x owl:differentFrom ?y` where `?x` and `?y` belong to the same
    /// `owl:sameAs` equivalence class (including `?x == ?y` via `eq-ref`).
    DifferentFrom { x: Term, y: Term },
    /// `eq-diff2` (`owl:members`) or `eq-diff3` (`owl:distinctMembers`): two entries in
    /// an `owl:AllDifferent` list map to the same `owl:sameAs` equivalence class.
    AllDifferent {
        rule: &'static str,
        axiom: Term,
        x: Term,
        y: Term,
    },
}

/// Result of compressed OWL 2 RL / Datalog reasoning with canonical Union-Find
/// `owl:sameAs` equivalence classes.
///
/// The derived tier stays in canonical form (`O(k)` per `k`-member `owl:sameAs` clique)
/// instead of materializing `O(k^2)` `owl:sameAs` pairs and replacement copies.
/// During [`crate::infer_compressed`], [`crate::ReasonOptions::max_inferred`] bounds the
/// canonical derived tier (`report().inferred` reports the canonical derived count), and
/// the same limit is retained to bound full expansion in [`expand_derived`](Self::expand_derived).
/// Entailment checks, triple-pattern queries, `owl:differentFrom` / `owl:AllDifferent`
/// inconsistency checks, and streaming expansion operate cleanly at this boundary.
pub struct CompressedClosure {
    pub(crate) graph: crate::graph::Graph,
    pub(crate) terms: Terms,
    pub(crate) report: crate::ReasonReport,
    pub(crate) same_as_id: u64,
    pub(crate) max_inferred: usize,
    pub(crate) cancel: Option<Arc<std::sync::atomic::AtomicBool>>,
    /// Cached exact derived counts so preflight + export never scan twice.
    pub(crate) cached_counts: std::sync::OnceLock<crate::predicate_components::DerivedCounts>,
    /// Declared last so all graph/term allocations drop before budget credit returns.
    pub(crate) _budget: Arc<Budget>,
}

impl CompressedClosure {
    /// Summary report of the reasoning run (iterations, millis, peak bytes, etc.).
    /// When compressed, `report.inferred` is the number of live canonical derived triples.
    pub fn report(&self) -> &crate::ReasonReport {
        &self.report
    }

    /// Number of live canonical derived triples held in the derived tier.
    pub fn canonical_derived_len(&self) -> usize {
        self.graph.live_triples()
    }

    /// Number of non-trivial `owl:sameAs` equivalence classes (size >= 2).
    pub fn equiv_class_count(&self) -> usize {
        self.graph.equiv().map_or(0, EquivTable::class_count)
    }

    /// Total number of terms participating in non-trivial `owl:sameAs` classes.
    pub fn equiv_member_count(&self) -> usize {
        self.graph.equiv().map_or(0, EquivTable::member_count)
    }

    /// Peak estimated heap bytes charged during the reasoning run.
    pub fn peak_bytes(&self) -> u64 {
        self.report.peak_bytes
    }

    /// Whether Union-Find `owl:sameAs` compression was active for this closure.
    pub fn is_compressed(&self) -> bool {
        self.graph.has_equiv()
    }

    /// Whether compact symmetric+transitive predicate components were active for at least
    /// one predicate in this closure.
    pub fn has_compact_components(&self) -> bool {
        self.graph.components().is_some_and(|c| !c.is_empty())
    }

    /// Number of active compact symmetric+transitive components across all admitted predicates.
    pub fn compact_component_count(&self) -> usize {
        self.graph.components().map_or(
            0,
            crate::predicate_components::PredicateComponents::active_component_count,
        )
    }

    /// Total number of active member resources across all admitted compact predicates.
    pub fn compact_member_count(&self) -> usize {
        self.graph.components().map_or(
            0,
            crate::predicate_components::PredicateComponents::active_member_count,
        )
    }

    /// Predicates that took the compact symmetric+transitive component path, in sorted ID order.
    pub fn compact_component_predicates(&self) -> Vec<Term> {
        let Some(comps) = self.graph.components() else {
            return Vec::new();
        };
        comps
            .admitted_predicates()
            .into_iter()
            .filter_map(|p| self.terms.term(p))
            .collect()
    }

    /// Symmetric+transitive candidate predicates that fell back to ordinary evaluation,
    /// paired with the reason each predicate fell back.
    pub fn compact_fallback_predicates(&self) -> Vec<(Term, &'static str)> {
        let Some(comps) = self.graph.components() else {
            return Vec::new();
        };
        comps
            .fallback_predicates()
            .iter()
            .filter_map(|&(p, reason)| self.terms.term(p).map(|t| (t, reason)))
            .collect()
    }

    /// Exact raw and valid-RDF derived triple counts in checked `u128` without expanding
    /// `owl:sameAs` cliques or compact symmetric+transitive predicate components. Cached
    /// on first successful call so subsequent preflight/export checks avoid recounting.
    pub fn exact_derived_counts(
        &self,
    ) -> anyhow::Result<crate::predicate_components::DerivedCounts> {
        if self
            .cancel
            .as_deref()
            .is_some_and(|c| c.load(std::sync::atomic::Ordering::Relaxed))
        {
            anyhow::bail!("reasoning cancelled");
        }
        if let Some(&counts) = self.cached_counts.get() {
            return Ok(counts);
        }
        let counts = exact_derived_counts(&self.graph, &self.terms, self.cancel.as_deref())?;
        let _ = self.cached_counts.set(counts);
        Ok(counts)
    }

    /// Exact count of valid RDF derived triples (`Σ |C|^2 - distinct asserted p triples`
    /// plus ordinary derived triples excluding component-owned predicates) in checked `u128`.
    pub fn exact_derived_count(&self) -> anyhow::Result<u128> {
        Ok(self.exact_derived_counts()?.valid_rdf)
    }

    fn lookup_existing_id(&self, term: &Term) -> Option<u64> {
        self.terms.lookup_id(term)
    }

    /// Whether `a` and `b` are equivalent under the mathematical `owl:sameAs` equivalence
    /// relation (reflexive `eq-ref`, symmetric `eq-sym`, and transitive `eq-trans`) in
    /// `O(1)` when compressed.
    ///
    /// Note that bundled OWL 2 RL profiles omit automatic `eq-ref` materialization; to
    /// check whether the RDF triple `(a, owl:sameAs, b)` is in the materialized RDF
    /// closure, use [`entails`](Self::entails).
    pub fn same_as(&self, a: &Term, b: &Term) -> anyhow::Result<bool> {
        if a == b {
            return Ok(true);
        }
        let (Some(ia), Some(ib)) = (self.lookup_existing_id(a), self.lookup_existing_id(b)) else {
            return Ok(false);
        };
        if let Some(eq) = self.graph.equiv() {
            Ok(eq.same_as(ia, ib))
        } else {
            self.graph.try_contains(&[ia, self.same_as_id, ib])
        }
    }

    /// All terms in `term`'s `owl:sameAs` equivalence class (always includes `term`), or
    /// the error of an index read that would leave members out.
    pub fn equiv_class(&self, term: &Term) -> anyhow::Result<Vec<Term>> {
        let Some(id) = self.lookup_existing_id(term) else {
            return Ok(vec![term.clone()]);
        };
        if let Some(eq) = self.graph.equiv() {
            let Some(members) = eq.members(id) else {
                return Ok(vec![term.clone()]);
            };
            Ok(members.iter().filter_map(|&m| self.terms.term(m)).collect())
        } else {
            let mut out = vec![term.clone()];
            let mut memo = crate::facts::Memo::default();
            self.graph
                .each_object(&mut memo, id, self.same_as_id, self.graph.len(), |o| {
                    if o != id
                        && let Some(t) = self.terms.term(o)
                    {
                        out.push(t);
                    }
                    Ok(true)
                })?;
            Ok(out)
        }
    }

    /// Whether `triple` is present in the exact RDF closure (asserted or derived),
    /// matching [`expand_derived`](Self::expand_derived) plus asserted base triples, in
    /// `O(1)` without expanding equivalence classes.
    pub fn entails(&self, triple: &oxrdf::Triple) -> anyhow::Result<bool> {
        let s_term: Term = triple.subject.clone().into();
        let p_term: Term = triple.predicate.clone().into();
        let (Some(s), Some(p), Some(o)) = (
            self.lookup_existing_id(&s_term),
            self.lookup_existing_id(&p_term),
            self.lookup_existing_id(&triple.object),
        ) else {
            return Ok(false);
        };
        if p == self.same_as_id {
            return if let Some(eq) = self.graph.equiv() {
                Ok(eq.has_same_as_triple(s, o))
            } else {
                self.graph.try_contains(&[s, self.same_as_id, o])
            };
        }
        if let Some(comps) = self.graph.components()
            && comps.owns_predicate(p)
        {
            return Ok(comps.contains(p, s, o));
        }
        let canon = self.graph.equiv_canonical([s, p, o]);
        self.graph.try_contains(&canon)
    }

    /// Query all entailed triples (asserted and derived) matching `(s, p, o)` via
    /// canonical rewriting and lazy equivalence-class / compact-component expansion of
    /// unbound positions, charging vector growth and decoded terms to the closure's budget.
    pub fn query_pattern(
        &self,
        s: Option<&Term>,
        p: Option<&Term>,
        o: Option<&Term>,
    ) -> anyhow::Result<Vec<oxrdf::Triple>> {
        let mut out = Vec::new();
        let mut out_held = Held::new(&self._budget);
        self.query_pattern_into(s, p, o, &mut out, &mut out_held)?;
        drop(out_held);
        Ok(out)
    }

    fn query_pattern_into(
        &self,
        s: Option<&Term>,
        p: Option<&Term>,
        o: Option<&Term>,
        out: &mut Vec<oxrdf::Triple>,
        out_held: &mut Held,
    ) -> anyhow::Result<()> {
        let cancel = self.cancel.as_deref();
        let is_cancelled = || cancel.is_some_and(|c| c.load(std::sync::atomic::Ordering::Relaxed));
        if is_cancelled() {
            anyhow::bail!("reasoning cancelled");
        }
        let resolve = |opt: Option<&Term>| -> Option<Option<u64>> {
            match opt {
                None => Some(None),
                Some(t) => self.lookup_existing_id(t).map(Some),
            }
        };
        let (Some(sid), Some(pid), Some(oid)) = (resolve(s), resolve(p), resolve(o)) else {
            return Ok(());
        };
        let push_decoded =
            |out: &mut Vec<oxrdf::Triple>, out_held: &mut Held, t: Triple| -> anyhow::Result<()> {
                let _ = push_decoded_triple_charged(&self.terms, &self._budget, out, out_held, t)?;
                Ok(())
            };

        let comps = self.graph.components().filter(|c| !c.is_empty());
        let emit_comp_matches = |out: &mut Vec<oxrdf::Triple>,
                                 out_held: &mut Held,
                                 p_id: u64,
                                 comp: &crate::predicate_components::PredicateComponent|
         -> anyhow::Result<()> {
            let mut members: Vec<u64> = Vec::new();
            let mut members_held = Held::new(&self._budget);
            let mut ticks = 0usize;
            match (sid, oid) {
                (Some(x), Some(y)) => {
                    if comp.contains(x, y) {
                        push_decoded(out, out_held, [x, p_id, y])?;
                    }
                }
                (Some(x), None) => {
                    if comp.members(x, &mut members, &mut members_held, cancel)? {
                        for &y in &members {
                            ticks += 1;
                            if ticks & 0x3FF == 0 && is_cancelled() {
                                anyhow::bail!("reasoning cancelled");
                            }
                            push_decoded(out, out_held, [x, p_id, y])?;
                        }
                    }
                }
                (None, Some(y)) => {
                    if comp.members(y, &mut members, &mut members_held, cancel)? {
                        for &x in &members {
                            ticks += 1;
                            if ticks & 0x3FF == 0 && is_cancelled() {
                                anyhow::bail!("reasoning cancelled");
                            }
                            push_decoded(out, out_held, [x, p_id, y])?;
                        }
                    }
                }
                (None, None) => {
                    let (roots, _roots_held) =
                        comp.collect_sorted_active_roots(&self._budget, cancel)?;
                    for root in roots {
                        comp.collect_sorted_component(
                            root,
                            &mut members,
                            &mut members_held,
                            cancel,
                        )?;
                        for &x in &members {
                            for &y in &members {
                                ticks += 1;
                                if ticks & 0x3FF == 0 && is_cancelled() {
                                    anyhow::bail!("reasoning cancelled");
                                }
                                push_decoded(out, out_held, [x, p_id, y])?;
                            }
                        }
                    }
                }
            }
            Ok(())
        };

        // Fast path when predicate is bound to a compact symmetric+transitive predicate.
        if let (Some(p_id), Some(comps)) = (pid, comps)
            && let Some(comp) = comps.get(p_id)
        {
            emit_comp_matches(out, out_held, p_id, comp)?;
            return Ok(());
        }

        let owned_by_comp = |pred: u64| comps.is_some_and(|c| c.owns_predicate(pred));

        let Some(eq) = self.graph.equiv() else {
            // Uncompressed fallback path: query base + derived directly (excluding compact preds).
            let mut seen: FxHashSet<Triple> = FxHashSet::default();
            let mut seen_held = Held::new(&self._budget);
            if let Some(base) = self.graph.base() {
                let mut err: Option<anyhow::Error> = None;
                base.for_each(sid, pid, oid, |t| {
                    if !owned_by_comp(t[1]) {
                        match crate::predicate_components::set_insert_charged(
                            &mut seen,
                            t,
                            &mut seen_held,
                        ) {
                            Ok(true) => {
                                if let Err(e) = push_decoded(out, out_held, t) {
                                    err = Some(e);
                                    return false;
                                }
                            }
                            Ok(false) => {}
                            Err(e) => {
                                err = Some(e.into());
                                return false;
                            }
                        }
                    }
                    true
                })?;
                if let Some(e) = err {
                    return Err(e);
                }
            }
            for r in self
                .graph
                .cands(sid, pid, oid, self.graph.offset(), self.graph.len())
                .iter()
            {
                if !self.graph.alive(r) {
                    continue;
                }
                let t = self.graph.triple(r);
                if crate::ir::lower::is_key(t[1]) || owned_by_comp(t[1]) {
                    continue;
                }
                if sid.is_none_or(|x| x == t[0])
                    && pid.is_none_or(|x| x == t[1])
                    && oid.is_none_or(|x| x == t[2])
                    && crate::predicate_components::set_insert_charged(
                        &mut seen,
                        t,
                        &mut seen_held,
                    )?
                {
                    push_decoded(out, out_held, t)?;
                }
            }
            drop(seen);
            drop(seen_held);
            if pid.is_none()
                && let Some(comps) = comps
            {
                let (preds, _preds_held) = comps.try_admitted_predicates(&self._budget)?;
                for p_id in preds {
                    if let Some(comp) = comps.get(p_id) {
                        emit_comp_matches(out, out_held, p_id, comp)?;
                    }
                }
            }
            return Ok(());
        };

        // Special fast path when predicate is bound to `owl:sameAs`.
        if pid == Some(self.same_as_id) {
            match (sid, oid) {
                (Some(x), Some(y)) => {
                    if eq.has_same_as_triple(x, y) {
                        push_decoded(out, out_held, [x, self.same_as_id, y])?;
                    }
                }
                (Some(x), None) => {
                    if let Some(ms) = eq.members(x) {
                        for &y in ms {
                            if y != x || eq.has_self_triple(x) {
                                push_decoded(out, out_held, [x, self.same_as_id, y])?;
                            }
                        }
                    } else if eq.has_self_triple(x) {
                        push_decoded(out, out_held, [x, self.same_as_id, x])?;
                    }
                }
                (None, Some(y)) => {
                    if let Some(ms) = eq.members(y) {
                        for &x in ms {
                            if x != y || eq.has_self_triple(y) {
                                push_decoded(out, out_held, [x, self.same_as_id, y])?;
                            }
                        }
                    } else if eq.has_self_triple(y) {
                        push_decoded(out, out_held, [y, self.same_as_id, y])?;
                    }
                }
                (None, None) => {
                    let (roots, _roots_held) = eq.try_sorted_roots(&self._budget)?;
                    for r in roots {
                        if let Some(ms) = eq.members(r) {
                            for &x in ms {
                                for &y in ms {
                                    if x != y {
                                        push_decoded(out, out_held, [x, self.same_as_id, y])?;
                                    }
                                }
                            }
                        }
                    }
                    for x in eq.all_self_triples() {
                        push_decoded(out, out_held, [x, self.same_as_id, x])?;
                    }
                }
            }
            return Ok(());
        }

        // Canonical lookup for non-`sameAs`, non-component (or unbound predicate) patterns.
        let cs = sid.map(|x| eq.rep(x));
        let cp = pid.map(|x| eq.rep(x));
        let co = oid.map(|x| eq.rep(x));
        let mut canon_hits: FxHashSet<Triple> = FxHashSet::default();
        let mut canon_held = Held::new(&self._budget);
        if let Some(base) = self.graph.base() {
            let mut err: Option<anyhow::Error> = None;
            base.for_each(cs, cp, co, |t| {
                if !owned_by_comp(t[1])
                    && self.graph.base_triple_visible(&t)
                    && let Err(e) = crate::predicate_components::set_insert_charged(
                        &mut canon_hits,
                        t,
                        &mut canon_held,
                    )
                {
                    err = Some(e.into());
                    return false;
                }
                true
            })?;
            if let Some(e) = err {
                return Err(e);
            }
        }
        for r in self
            .graph
            .cands(cs, cp, co, self.graph.offset(), self.graph.len())
            .iter()
        {
            if !self.graph.alive(r) {
                continue;
            }
            let t = self.graph.triple(r);
            if crate::ir::lower::is_key(t[1]) || t[1] == self.same_as_id || owned_by_comp(t[1]) {
                continue;
            }
            if cs.is_none_or(|x| x == t[0])
                && cp.is_none_or(|x| x == t[1])
                && co.is_none_or(|x| x == t[2])
            {
                crate::predicate_components::set_insert_charged(
                    &mut canon_hits,
                    t,
                    &mut canon_held,
                )?;
            }
        }
        for [ms, mp, mo] in canon_hits {
            let s_slice: &[u64] = match sid {
                Some(ref x) => std::slice::from_ref(x),
                None => eq.members(ms).unwrap_or(std::slice::from_ref(&ms)),
            };
            let p_slice: &[u64] = match pid {
                Some(ref x) => std::slice::from_ref(x),
                None => eq.members(mp).unwrap_or(std::slice::from_ref(&mp)),
            };
            let o_slice: &[u64] = match oid {
                Some(ref x) => std::slice::from_ref(x),
                None => eq.members(mo).unwrap_or(std::slice::from_ref(&mo)),
            };
            for &x in s_slice {
                for &y in p_slice {
                    for &z in o_slice {
                        push_decoded(out, out_held, [x, y, z])?;
                    }
                }
            }
        }
        drop(canon_held);
        // If predicate was unbound, also include matching `owl:sameAs` and compact component pairs.
        if pid.is_none() {
            let same_term = Term::NamedNode(oxrdf::NamedNode::new_unchecked(OWL_SAME_AS));
            self.query_pattern_into(s, Some(&same_term), o, out, out_held)?;
            if let Some(comps) = comps {
                let (preds, _preds_held) = comps.try_admitted_predicates(&self._budget)?;
                for p_id in preds {
                    if let Some(comp) = comps.get(p_id) {
                        emit_comp_matches(out, out_held, p_id, comp)?;
                    }
                }
            }
        }
        Ok(())
    }

    /// Detect `owl:sameAs` inconsistencies (`eq-diff1`, `eq-diff2`, `eq-diff3`) in `O(N)`
    /// directly over the Union-Find equivalence table without expanding `owl:sameAs` cliques,
    /// and with exact explicit-closure parity when compression is disabled or fell back.
    pub fn check_sameas_inconsistencies(&self) -> anyhow::Result<Vec<SameAsConflict>> {
        let mut conflicts = Vec::new();
        let diff_from = self.lookup_existing_id(&Term::NamedNode(oxrdf::NamedNode::new_unchecked(
            OWL_DIFFERENT_FROM,
        )));
        let all_diff = self.lookup_existing_id(&Term::NamedNode(oxrdf::NamedNode::new_unchecked(
            OWL_ALL_DIFFERENT,
        )));
        let members_p = self.lookup_existing_id(&Term::NamedNode(oxrdf::NamedNode::new_unchecked(
            OWL_MEMBERS,
        )));
        let distinct_p = self.lookup_existing_id(&Term::NamedNode(
            oxrdf::NamedNode::new_unchecked(OWL_DISTINCT_MEMBERS),
        ));
        let rdf_type = self.lookup_existing_id(&Term::NamedNode(rdf::TYPE.into_owned()));

        let rep = |x: u64| self.graph.equiv_rep(x);
        let same_ids = |a: u64, b: u64| -> anyhow::Result<bool> {
            if let Some(eq) = self.graph.equiv() {
                Ok(eq.same_as(a, b))
            } else if a == b {
                Ok(true)
            } else {
                Ok(self.graph.try_contains(&[a, self.same_as_id, b])?
                    || self.graph.try_contains(&[b, self.same_as_id, a])?)
            }
        };

        // 1. eq-diff1: ?x owl:differentFrom ?y with same_as(?x, ?y)
        if let Some(df) = diff_from {
            let mut seen: FxHashSet<(u64, u64)> = FxHashSet::default();
            if let Some(base) = self.graph.base() {
                let mut err: Option<anyhow::Error> = None;
                base.for_each(None, Some(df), None, |t| match same_ids(t[0], t[2]) {
                    Ok(true) => {
                        if seen.insert((rep(t[0]), rep(t[2])))
                            && let (Some(x), Some(y)) =
                                (self.terms.term(t[0]), self.terms.term(t[2]))
                        {
                            conflicts.push(SameAsConflict::DifferentFrom { x, y });
                        }
                        true
                    }
                    Ok(false) => true,
                    Err(e) => {
                        err = Some(e);
                        false
                    }
                })?;
                if let Some(e) = err {
                    return Err(e);
                }
            }
            for r in self
                .graph
                .cands(None, Some(df), None, self.graph.offset(), self.graph.len())
                .iter()
            {
                if !self.graph.alive(r) {
                    continue;
                }
                let t = self.graph.triple(r);
                if t[1] == df
                    && same_ids(t[0], t[2])?
                    && seen.insert((rep(t[0]), rep(t[2])))
                    && let (Some(x), Some(y)) = (self.terms.term(t[0]), self.terms.term(t[2]))
                {
                    conflicts.push(SameAsConflict::DifferentFrom { x, y });
                }
            }
        }

        // 2. eq-diff2 (owl:members) & eq-diff3 (owl:distinctMembers)
        if let (Some(ad), Some(rt)) = (all_diff, rdf_type) {
            let mut axioms: Vec<u64> = Vec::new();
            if let Some(base) = self.graph.base() {
                base.for_each(None, Some(rt), Some(ad), |t| {
                    axioms.push(t[0]);
                    true
                })?;
            }
            for r in self
                .graph
                .cands(
                    None,
                    Some(rt),
                    Some(ad),
                    self.graph.offset(),
                    self.graph.len(),
                )
                .iter()
            {
                if self.graph.alive(r) {
                    let t = self.graph.triple(r);
                    if t[1] == rt && t[2] == ad {
                        axioms.push(t[0]);
                    }
                }
            }
            axioms.sort_unstable();
            axioms.dedup();
            let mut memo = crate::facts::Memo::default();
            let mut seen_lists: FxHashSet<(&'static str, u64, u64)> = FxHashSet::default();
            let end = self.graph.len();
            let compressed = self.graph.equiv().is_some();
            for ax in axioms {
                for (rule, pred_opt) in [("eq-diff2", members_p), ("eq-diff3", distinct_p)] {
                    let Some(pred) = pred_opt else {
                        continue;
                    };
                    let mut lists: Vec<u64> = Vec::new();
                    if let Some(base) = self.graph.base() {
                        base.for_each(Some(ax), Some(pred), None, |t| {
                            lists.push(t[2]);
                            true
                        })?;
                    }
                    let ax_rep = rep(ax);
                    for r in self
                        .graph
                        .cands(Some(ax_rep), Some(pred), None, self.graph.offset(), end)
                        .iter()
                    {
                        if self.graph.alive(r) {
                            let t = self.graph.triple(r);
                            if t[0] == ax_rep && t[1] == pred {
                                lists.push(t[2]);
                            }
                        }
                    }
                    lists.sort_unstable();
                    lists.dedup();
                    for head in lists {
                        if !seen_lists.insert((rule, ax_rep, rep(head))) {
                            continue;
                        }
                        let Some(items) = self.graph.list(
                            &mut memo,
                            head,
                            self.terms.rdf_first,
                            self.terms.rdf_rest,
                            self.terms.rdf_nil,
                            end,
                        )?
                        else {
                            continue;
                        };
                        if compressed {
                            let mut by_rep: FxHashMap<u64, u64> = FxHashMap::default();
                            for m in items {
                                let r = rep(m);
                                if let Some(&prev) = by_rep.get(&r) {
                                    if let (Some(axiom), Some(x), Some(y)) = (
                                        self.terms.term(ax),
                                        self.terms.term(prev),
                                        self.terms.term(m),
                                    ) {
                                        conflicts.push(SameAsConflict::AllDifferent {
                                            rule,
                                            axiom,
                                            x,
                                            y,
                                        });
                                    }
                                } else {
                                    by_rep.insert(r, m);
                                }
                            }
                        } else {
                            // Uncompressed / fallback path: resolve equivalence classes from
                            // the explicit `owl:sameAs` relation in base + derived tiers.
                            let item_set: FxHashSet<u64> = items.iter().copied().collect();
                            let mut first_in_class: FxHashMap<u64, u64> = FxHashMap::default();
                            for m in items {
                                if let Some(&prev) = first_in_class.get(&m) {
                                    if let (Some(axiom), Some(x), Some(y)) = (
                                        self.terms.term(ax),
                                        self.terms.term(prev),
                                        self.terms.term(m),
                                    ) {
                                        conflicts.push(SameAsConflict::AllDifferent {
                                            rule,
                                            axiom,
                                            x,
                                            y,
                                        });
                                    }
                                } else {
                                    first_in_class.insert(m, m);
                                    if let Some(base) = self.graph.base() {
                                        base.for_each(Some(m), Some(self.same_as_id), None, |t| {
                                            if item_set.contains(&t[2]) {
                                                first_in_class.entry(t[2]).or_insert(m);
                                            }
                                            true
                                        })?;
                                        base.for_each(None, Some(self.same_as_id), Some(m), |t| {
                                            if item_set.contains(&t[0]) {
                                                first_in_class.entry(t[0]).or_insert(m);
                                            }
                                            true
                                        })?;
                                    }
                                    for r in self
                                        .graph
                                        .cands(
                                            Some(m),
                                            Some(self.same_as_id),
                                            None,
                                            self.graph.offset(),
                                            end,
                                        )
                                        .iter()
                                    {
                                        if self.graph.alive(r) {
                                            let t = self.graph.triple(r);
                                            if t[0] == m
                                                && t[1] == self.same_as_id
                                                && item_set.contains(&t[2])
                                            {
                                                first_in_class.entry(t[2]).or_insert(m);
                                            }
                                        }
                                    }
                                    for r in self
                                        .graph
                                        .cands(
                                            None,
                                            Some(self.same_as_id),
                                            Some(m),
                                            self.graph.offset(),
                                            end,
                                        )
                                        .iter()
                                    {
                                        if self.graph.alive(r) {
                                            let t = self.graph.triple(r);
                                            if t[2] == m
                                                && t[1] == self.same_as_id
                                                && item_set.contains(&t[0])
                                            {
                                                first_in_class.entry(t[0]).or_insert(m);
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
        Ok(conflicts)
    }

    /// Stream every valid RDF derived triple (excluding asserted base triples) to `sink`
    /// with `O(1)` extra memory, expanding equivalence classes lazily.
    pub fn stream_derived<F>(&self, mut sink: F) -> anyhow::Result<u64>
    where
        F: FnMut(oxrdf::Triple) -> anyhow::Result<bool>,
    {
        let mut emitted = 0u64;
        stream_derived_ids(&self.graph, self.cancel.as_deref(), |t| {
            if !self.terms.valid(&t) {
                return Ok(true);
            }
            let (Some(s), _s_held) = self.terms.term_admitted(t[0], &self._budget)? else {
                return Ok(true);
            };
            let (Some(Term::NamedNode(p)), _p_held) =
                self.terms.term_admitted(t[1], &self._budget)?
            else {
                return Ok(true);
            };
            let (Some(o), _o_held) = self.terms.term_admitted(t[2], &self._budget)? else {
                return Ok(true);
            };
            let s = match s {
                Term::NamedNode(n) => oxrdf::NamedOrBlankNode::NamedNode(n),
                Term::BlankNode(b) => oxrdf::NamedOrBlankNode::BlankNode(b),
                Term::Literal(_) | Term::Triple(_) => return Ok(true),
            };
            emitted += 1;
            sink(oxrdf::Triple::new(s, p, o))
        })?;
        Ok(emitted)
    }

    /// Stream every valid RDF derived triple as N-Triples directly into `writer` with
    /// bounded memory, preflighting `max_inferred` before emitting the first byte and
    /// caching escaped lexical encodings of compact component members under budget.
    pub fn write_derived_ntriples<W: std::io::Write>(&self, writer: W) -> anyhow::Result<u64> {
        const EXPORT_BUF_BYTES: usize = 256 * 1024;
        let counts = self.exact_derived_counts()?;
        if counts.raw > self.max_inferred as u128 {
            return Err(crate::InferredLimitExceeded {
                limit: self.max_inferred,
                context: " (exporting derived triples)".into(),
            }
            .into());
        }
        let _buf_held = Held::try_new(&self._budget, EXPORT_BUF_BYTES)?;
        let mut buf = std::io::BufWriter::with_capacity(EXPORT_BUF_BYTES, writer);
        let mut emitted = 0u64;
        {
            let mut ser = oxttl::NTriplesSerializer::new().for_writer(&mut buf);
            stream_non_component_derived_ids(&self.graph, self.cancel.as_deref(), |t| {
                if !self.terms.valid(&t) {
                    return Ok(true);
                }
                let (Some(s), _s_held) = self.terms.term_admitted(t[0], &self._budget)? else {
                    return Ok(true);
                };
                let (Some(Term::NamedNode(p)), _p_held) =
                    self.terms.term_admitted(t[1], &self._budget)?
                else {
                    return Ok(true);
                };
                let (Some(o), _o_held) = self.terms.term_admitted(t[2], &self._budget)? else {
                    return Ok(true);
                };
                let s = match s {
                    Term::NamedNode(n) => oxrdf::NamedOrBlankNode::NamedNode(n),
                    Term::BlankNode(b) => oxrdf::NamedOrBlankNode::BlankNode(b),
                    Term::Literal(_) | Term::Triple(_) => return Ok(true),
                };
                ser.serialize_triple(oxrdf::TripleRef::new(s.as_ref(), p.as_ref(), o.as_ref()))?;
                emitted += 1;
                Ok(true)
            })?;
        }
        if let Some(comps) = self.graph.components()
            && !comps.is_empty()
        {
            let (preds, _preds_held) = comps.try_admitted_predicates(&self._budget)?;
            for p in preds {
                let Some(comp) = comps.get(p) else {
                    continue;
                };
                let n = comp.write_derived_ntriples(
                    self.graph.base(),
                    &self.terms,
                    &self._budget,
                    self.cancel.as_deref(),
                    &mut buf,
                )?;
                emitted = emitted.saturating_add(n);
            }
        }
        std::io::Write::flush(&mut buf)?;
        drop(buf);
        drop(_buf_held);
        Ok(emitted)
    }

    /// Materialize all valid RDF derived triples into a `Vec<Triple>`, enforcing the
    /// [`crate::ReasonOptions::max_inferred`] cap, memory budget preflight, charged vector
    /// and term decoding, and cancellation flag captured at [`crate::infer_compressed`] time.
    ///
    /// For huge `owl:sameAs` or symmetric+transitive cliques, prefer [`entails`](Self::entails),
    /// [`query_pattern`](Self::query_pattern), [`exact_derived_count`](Self::exact_derived_count),
    /// [`write_derived_ntriples`](Self::write_derived_ntriples),
    /// [`check_sameas_inconsistencies`](Self::check_sameas_inconsistencies),
    /// or [`stream_derived`](Self::stream_derived).
    pub fn expand_derived(&self) -> anyhow::Result<Vec<oxrdf::Triple>> {
        let counts = self.exact_derived_counts()?;
        if counts.raw > self.max_inferred as u128 {
            return Err(crate::InferredLimitExceeded {
                limit: self.max_inferred,
                context: " (expanding compressed equivalence classes)".into(),
            }
            .into());
        }
        let Some(min_bytes) = crate::predicate_components::checked_vec_layout_bytes(
            counts.valid_rdf,
            size_of::<oxrdf::Triple>(),
        ) else {
            anyhow::bail!(
                "derived triple vector layout overflow for {} triples",
                counts.valid_rdf
            );
        };
        self._budget
            .check_fit_after(0, min_bytes)
            .map_err(|e| e.with_context(" (expanding compressed closure)".into()))?;
        let mut out = Vec::new();
        let mut out_held = Held::new(&self._budget);
        let mut raw_seen = 0usize;
        stream_derived_ids(&self.graph, self.cancel.as_deref(), |t| {
            raw_seen += 1;
            if raw_seen > self.max_inferred {
                return Err(crate::InferredLimitExceeded {
                    limit: self.max_inferred,
                    context: " (expanding compressed equivalence classes)".into(),
                }
                .into());
            }
            if !self.terms.valid(&t) {
                return Ok(true);
            }
            let _ = push_decoded_triple_charged(
                &self.terms,
                &self._budget,
                &mut out,
                &mut out_held,
                t,
            )?;
            Ok(true)
        })?;
        drop(out_held);
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn union_find_small_to_large_and_budget_accounting() {
        let budget = Budget::unlimited();
        let mut pinned = FxHashSet::default();
        pinned.insert(500);
        let mut uf = EquivTable::new(1, true, pinned, &budget).unwrap();
        assert!(uf.is_empty());
        assert_eq!(uf.rep(10), 10);
        assert!(!uf.is_plural(10));

        // Build a 1,000-node chain and verify O(k) memory & O(1) queries.
        for i in 0..999u64 {
            let out = uf.union(1000 + i, 1001 + i).unwrap();
            assert!(matches!(out, UnionOutcome::Merged { .. }));
        }
        assert_eq!(uf.class_count(), 1);
        assert_eq!(uf.member_count(), 1000);
        let root = uf.rep(1000);
        for i in 0..1000u64 {
            assert_eq!(uf.rep(1000 + i), root);
            assert!(uf.same_as(1000, 1000 + i));
            assert!(uf.is_plural(1000 + i));
        }
        assert_eq!(uf.class_size(1000), 1000);
        // Memory for 1,000 members should be well under 128 KiB (O(k)).
        assert!(
            uf.heap_bytes() < 128 * 1024,
            "heap_bytes={}",
            uf.heap_bytes()
        );
        assert_eq!(uf.held.bytes(), uf.heap_bytes());
        assert!(budget.used() >= uf.heap_bytes());

        // Merging with a pinned constant promotes the pinned constant to canonical root.
        let out = uf.union(500, 1050).unwrap();
        assert_eq!(
            out,
            UnionOutcome::Merged {
                demoted: root,
                kept: 500,
                kept_was_singleton: true
            }
        );
        assert_eq!(uf.rep(1000), 500);
        assert_eq!(uf.rep(1999), 500);
        assert_eq!(uf.class_size(500), 1001);
        assert_eq!(uf.held.bytes(), uf.heap_bytes());
        assert!(budget.used() >= uf.heap_bytes());
    }

    #[test]
    fn pinned_conflict_is_detected() {
        let budget = Budget::unlimited();
        let mut pinned = FxHashSet::default();
        pinned.insert(10);
        pinned.insert(20);
        let mut uf = EquivTable::new(1, true, pinned, &budget).unwrap();
        assert!(matches!(
            uf.union(10, 100).unwrap(),
            UnionOutcome::Merged { kept: 10, .. }
        ));
        assert!(matches!(
            uf.union(20, 200).unwrap(),
            UnionOutcome::Merged { kept: 20, .. }
        ));
        assert_eq!(uf.union(100, 200).unwrap(), UnionOutcome::PinnedConflict);
    }

    #[test]
    fn budget_limit_is_enforced_before_allocation() {
        let budget = Budget::new(Some(1024));
        let mut uf = EquivTable::new(1, true, FxHashSet::default(), &budget).unwrap();
        let mut failed = false;
        for i in 0..500u64 {
            if uf.union(100 + i, 101 + i).is_err() {
                failed = true;
                break;
            }
        }
        assert!(failed, "expected budget limit to refuse large union-find");
    }

    #[test]
    fn many_disjoint_pairs_stay_linear_and_exact_accounting() {
        let budget = Budget::unlimited();
        let mut uf = EquivTable::new(1, true, FxHashSet::default(), &budget).unwrap();
        let n = 10_000u64;
        let t0 = std::time::Instant::now();
        for i in 0..n {
            assert!(matches!(
                uf.union(10_000 + 2 * i, 10_000 + 2 * i + 1).unwrap(),
                UnionOutcome::Merged { .. }
            ));
        }
        // Merge every adjacent pair of pairs (tests the `(true, true)` branch too).
        for i in (0..n).step_by(2) {
            assert!(matches!(
                uf.union(10_000 + 2 * i, 10_000 + 2 * (i + 1)).unwrap(),
                UnionOutcome::Merged { .. }
            ));
        }
        let elapsed = t0.elapsed();
        assert_eq!(uf.class_count(), (n / 2) as usize);
        assert_eq!(uf.member_count(), (2 * n) as usize);
        let exact_vec_bytes: usize = uf
            .classes
            .values()
            .map(|v| v.capacity() * size_of::<u64>())
            .sum();
        assert_eq!(uf.member_vec_bytes, exact_vec_bytes);
        assert_eq!(uf.held.bytes(), uf.heap_bytes());
        assert!(
            elapsed.as_secs() < 5,
            "10k disjoint pairs took {elapsed:?} (should be linear)"
        );
    }

    #[test]
    fn preprocessing_scans_poll_cancellation_mid_walk() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        // 1. `SameAsSchemaGuard::base_has_custom` polls through `Base::for_each_metered`
        //    even when every row in the `Osp` scan belongs to an unselected named graph
        //    and is discarded before the callback.
        let store = sparkles_core::store::Store::in_memory(Default::default());
        let mut trig = String::from(
            "@prefix owl: <http://www.w3.org/2002/07/owl#> .\n\
             @prefix ex: <http://ex.org/> .\n\
             <http://ex.org/unselected> {\n",
        );
        for i in 0..4_500 {
            trig += &format!("  ex:item{i} ex:p owl:sameAs .\n");
        }
        trig += "}\n";
        store
            .load(&[sparkles_core::io::Source::from_bytes(
                trig.into_bytes(),
                sparkles_core::io::RdfFormat::TriG,
                None,
            )])
            .unwrap();
        let snap = store.snapshot();
        let terms = Terms::new(snap.clone());
        let same_as = terms
            .id_for(&Term::NamedNode(oxrdf::NamedNode::new_unchecked(
                OWL_SAME_AS,
            )))
            .unwrap();
        let guard = SameAsSchemaGuard::new(same_as, &terms).unwrap();
        // Select only the empty default graph so all 4,500 named-graph rows are filtered out.
        let base = crate::facts::Base::new(snap, &[sparkles_core::id::Id::DEFAULT_GRAPH]).unwrap();

        // Poll 1 = entry check, Poll 2 = between-scan check (subject scan is empty),
        // Poll 3 = first 1,024 raw rows discarded by graph filtering inside `Osp`,
        // Poll 4 = second 1,024 raw rows (2,048 total).
        // Refusing on poll 4 cannot be satisfied by a final-flush-only scan (at most 3
        // polls) and stops well before scanning all 4,500 rows (which would trigger 7 polls).
        let polls = AtomicUsize::new(0);
        let err = guard
            .base_has_custom(&base, &mut || {
                let n = polls.fetch_add(1, Ordering::Relaxed) + 1;
                if n >= 4 {
                    anyhow::bail!("reasoning cancelled at poll {n}");
                }
                Ok(())
            })
            .expect_err("base_has_custom must cancel mid-scan across unselected-graph rows");
        assert!(err.to_string().contains("cancelled at poll 4"), "{err:#}");
        assert_eq!(polls.load(Ordering::Relaxed), 4);

        // 2. `EquivTable::try_extra_derived_selfs` polls `stopped` mid-walk on a 4,001-member
        //    class: poll 1 = entry check, poll 2 = tick 1,024, poll 3 = tick 2,048.
        //    Refusing on poll 3 cannot be satisfied by entry + post-walk checks alone (at
        //    most 2 polls) and proves early exit before finishing all 4,001 members.
        let budget = Budget::unlimited();
        let mut uf = EquivTable::new(1, true, FxHashSet::default(), &budget).unwrap();
        for i in 0..4_000u64 {
            uf.union(10_000 + i, 10_001 + i).unwrap();
        }
        uf.record_derived_self_class(10_000).unwrap();
        let walk_polls = AtomicUsize::new(0);
        let err2 = uf
            .try_extra_derived_selfs(&budget, &|| walk_polls.fetch_add(1, Ordering::Relaxed) >= 2)
            .expect_err("try_extra_derived_selfs must cancel mid-class-walk");
        assert!(err2.to_string().contains("cancelled"), "{err2:#}");
        assert_eq!(
            walk_polls.load(Ordering::Relaxed),
            3,
            "entry poll (1) and first inner poll (2) pass; second inner poll (3) stops early"
        );
    }
}
