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
    pinned: FxHashSet<u64>,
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
            pinned,
            held,
            merges: 0,
        })
    }

    pub(crate) fn heap_bytes(&self) -> usize {
        let mut n = table_bytes(self.parent.capacity(), size_of::<(u64, u64)>());
        n += table_bytes(self.classes.capacity(), size_of::<(u64, Vec<u64>)>());
        n += self
            .classes
            .values()
            .map(|v| v.capacity() * size_of::<u64>())
            .sum::<usize>();
        n += table_bytes(self.pinned.capacity(), size_of::<u64>());
        n
    }

    #[inline]
    pub(crate) fn same_as_id(&self) -> u64 {
        self.same_as
    }

    #[inline]
    pub(crate) fn irreflexive(&self) -> bool {
        self.irreflexive
    }

    #[inline]
    pub(crate) fn is_empty(&self) -> bool {
        self.classes.is_empty()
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

    /// Sorted list of all plural class roots, for deterministic iteration.
    pub(crate) fn sorted_roots(&self) -> Vec<u64> {
        let mut roots: Vec<u64> = self.classes.keys().copied().collect();
        roots.sort_unstable();
        roots
    }

    /// All terms currently mapped to a representative other than themselves.
    pub(crate) fn non_rep_members(&self) -> Vec<u64> {
        self.parent
            .iter()
            .filter_map(|(&m, &r)| (m != r).then_some(m))
            .collect()
    }

    /// Sort each equivalence class member list in ascending ID order so expansion and
    /// queries are deterministic regardless of union order.
    pub(crate) fn sort_all_classes(&mut self) {
        for members in self.classes.values_mut() {
            members.sort_unstable();
        }
    }

    /// Merge the equivalence classes of `a` and `b`, charging any allocation growth to
    /// the budget before mutating.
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

        match (kept_in, demoted_in) {
            (false, false) => {
                // Both are singletons: add 2 entries to `parent`, 1 entry to `classes`,
                // and a 2-element member Vec.
                let parent_add = map_growth_bytes(&self.parent, 2);
                let classes_add = map_growth_bytes(&self.classes, 1);
                let vec_bytes = 2 * size_of::<u64>();
                self.held.try_grow(parent_add + classes_add + vec_bytes)?;
                self.parent.reserve(2);
                self.classes.reserve(1);
                self.parent.insert(kept, kept);
                self.parent.insert(demoted, kept);
                self.classes.insert(kept, vec![kept, demoted]);
            }
            (true, false) => {
                // `kept` is plural, `demoted` is singleton: add 1 entry to `parent` and
                // push `demoted` to `classes[kept]`.
                let parent_add = map_growth_bytes(&self.parent, 1);
                let vec_add = vec_growth_bytes(&self.classes[&kept], 1);
                self.held.try_grow(parent_add + vec_add)?;
                self.parent.reserve(1);
                self.parent.insert(demoted, kept);
                self.classes.get_mut(&kept).expect("present").push(demoted);
            }
            (false, true) => {
                // `kept` is singleton (pinned), `demoted` is plural: move `demoted`'s
                // Vec under `kept`, push `kept`, and flatten all parent pointers to `kept`.
                let parent_add = map_growth_bytes(&self.parent, 1);
                let classes_add = map_growth_bytes(&self.classes, 1);
                let vec_add = vec_growth_bytes(&self.classes[&demoted], 1);
                self.held.try_grow(parent_add + classes_add + vec_add)?;
                self.parent.reserve(1);
                let mut members = self.classes.remove(&demoted).expect("present");
                for &m in &members {
                    if let Some(slot) = self.parent.get_mut(&m) {
                        *slot = kept;
                    }
                }
                self.parent.insert(kept, kept);
                members.push(kept);
                self.classes.insert(kept, members);
            }
            (true, true) => {
                // Both are plural: charge growth of `classes[kept]` BEFORE removing `demoted`.
                let add_len = self.classes[&demoted].len();
                let vec_add = vec_growth_bytes(&self.classes[&kept], add_len);
                self.held.try_grow(vec_add)?;
                let small = self.classes.remove(&demoted).expect("present");
                for &m in &small {
                    if let Some(slot) = self.parent.get_mut(&m) {
                        *slot = kept;
                    }
                }
                self.classes
                    .get_mut(&kept)
                    .expect("present")
                    .extend_from_slice(&small);
                drop(small);
            }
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

/// Detected `owl:sameAs` compression plan for a compiled rule set.
#[derive(Debug)]
pub(crate) struct SameAsPlan {
    pub same_as: u64,
    pub irreflexive: bool,
    /// Rule indices completely replaced by Union-Find canonical compression.
    pub replaced: FxHashSet<usize>,
    /// Rules like `eq-class` / `eq-prop` evaluated directly over plural class roots.
    pub unary_eq: Vec<UnaryEqRule>,
    /// Remaining rules containing `notEqual(?a, ?b)` that can newly fire when a term
    /// transitions from a singleton class to a plural class.
    pub plural_sensitive: Vec<usize>,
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
    ) -> Result<Option<SameAsPlan>, BudgetFailure> {
        if magic.is_some() {
            return Ok(None);
        }
        if !crate::closure::Closures::admits(rules, terms)? {
            return Ok(None);
        }
        // Only activate when every builtin in the program is compatible with canonical
        // IRI/BNode equivalence (no lexical/bnode-inspection builtins).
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
                ) {
                    return Ok(None);
                }
            }
        }
        let same_as = terms.id_for(&Term::NamedNode(oxrdf::NamedNode::new_unchecked(
            OWL_SAME_AS,
        )))?;

        let mut eq_sym: Option<usize> = None;
        let mut eq_trans: Option<(usize, bool)> = None;
        let mut eq_rep_s: Option<usize> = None;
        let mut eq_rep_p: Option<usize> = None;
        let mut eq_rep_o: Option<usize> = None;
        let mut unary_eq: Vec<UnaryEqRule> = Vec::new();
        let mut replaced: FxHashSet<usize> = FxHashSet::default();

        for (i, r) in rules.iter().enumerate() {
            if is_eq_sym(r, same_as) {
                eq_sym = Some(i);
                replaced.insert(i);
            } else if let Some(irr) = match_eq_trans(r, same_as) {
                eq_trans = Some((i, irr));
                replaced.insert(i);
            } else if is_eq_rep(r, same_as, 0) {
                eq_rep_s = Some(i);
                replaced.insert(i);
            } else if is_eq_rep(r, same_as, 1) {
                eq_rep_p = Some(i);
                replaced.insert(i);
            } else if is_eq_rep(r, same_as, 2) {
                eq_rep_o = Some(i);
                replaced.insert(i);
            } else if let Some(u) = match_unary_eq(r, same_as) {
                unary_eq.push(u);
                replaced.insert(i);
            }
        }

        // All 5 congruence rules must be present so canonical rewriting is both sound
        // and complete for the rule set.
        let (Some(_), Some((_, irreflexive)), Some(_), Some(_), Some(_)) =
            (eq_sym, eq_trans, eq_rep_s, eq_rep_p, eq_rep_o)
        else {
            return Ok(None);
        };

        // Refuse if any non-replaced rule directly reads `owl:sameAs` in a body atom.
        for (i, r) in rules.iter().enumerate() {
            if replaced.contains(&i) {
                continue;
            }
            if r.atoms.iter().any(|a| a.p == Slot::Const(same_as)) {
                return Ok(None);
            }
        }

        // Collect pinned rule constants and plural-sensitive `notEqual` rules.
        let mut pinned: FxHashSet<u64> = FxHashSet::default();
        let mut plural_sensitive: Vec<usize> = Vec::new();
        for (i, r) in rules.iter().enumerate() {
            if replaced.contains(&i) {
                continue;
            }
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

        Ok(Some(SameAsPlan {
            same_as,
            irreflexive,
            replaced,
            unary_eq,
            plural_sensitive,
            pinned,
            list_ids,
        }))
    }

    #[inline]
    pub(crate) fn replaces(&self, ri: usize) -> bool {
        self.replaced.contains(&ri)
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
fn is_eq_rep(r: &CRule, same_as: u64, pos: usize) -> bool {
    let [CHead::Triple(hs, hp, ho)] = r.head.as_slice() else {
        return false;
    };
    if r.atoms.len() != 2 || r.nvars != 4 {
        return false;
    }
    let (eq_atom, fact_atom) = if r.atoms[0].p == Slot::Const(same_as) {
        (&r.atoms[0], &r.atoms[1])
    } else if r.atoms[1].p == Slot::Const(same_as) {
        (&r.atoms[1], &r.atoms[0])
    } else {
        return false;
    };
    let (Some(v), Some(v2)) = (var(eq_atom.s), var(eq_atom.o)) else {
        return false;
    };
    let (Some(fs), Some(fp), Some(fo)) = (var(fact_atom.s), var(fact_atom.p), var(fact_atom.o))
    else {
        return false;
    };
    let fvars = [fs, fp, fo];
    if fvars[0] == fvars[1] || fvars[1] == fvars[2] || fvars[0] == fvars[2] {
        return false;
    }
    if fvars[pos] != v || fvars.contains(&v2) {
        return false;
    }
    let mut expected_head = [Slot::Var(fs), Slot::Var(fp), Slot::Var(fo)];
    expected_head[pos] = Slot::Var(v2);
    if [*hs, *hp, *ho] != expected_head {
        return false;
    }
    // Builtins: must allow optional `notEqual(v, v2)` and optional `notEqual(fp, same_as)`.
    for b in &r.builtins {
        if is_not_equal_vars(b, v, v2) {
            continue;
        }
        let skips_same_as = b.kind == BuiltinKind::NotEqual
            && b.args.len() == 2
            && ((b.args[0] == Slot::Var(fp) && b.args[1] == Slot::Const(same_as))
                || (b.args[1] == Slot::Var(fp) && b.args[0] == Slot::Const(same_as)));
        if skips_same_as {
            continue;
        }
        return false;
    }
    true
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
    match r.builtins.as_slice() {
        [] => {}
        [b] if is_not_equal_vars(b, x, y) => {}
        _ => return None,
    }
    Some(UnaryEqRule {
        guard_p,
        guard_o,
        head_p: *head_p,
    })
}

/// Whether `r` has a `notEqual(?a, ?b)` builtin whose firing when `?a == ?b` (for a
/// plural equivalence class) could derive a non-trivial canonical triple.
fn is_plural_sensitive(r: &CRule, same_as: u64) -> bool {
    let has_ne = r.builtins.iter().any(|b| {
        b.kind == BuiltinKind::NotEqual
            && b.args.len() == 2
            && b.args[0] != b.args[1]
            && matches!(b.args[0], Slot::Var(_))
            && matches!(b.args[1], Slot::Var(_))
    });
    if !has_ne {
        return false;
    }
    // Rules whose only head is `owl:sameAs` are trivially no-ops when the two head
    // terms already share the same canonical representative.
    if r.head
        .iter()
        .all(|h| matches!(h, CHead::Triple(_, Slot::Const(p), _) if *p == same_as))
    {
        return false;
    }
    true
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

    /// Verify that `base` has no non-standard schema axioms on `owl:sameAs`.
    pub(crate) fn base_has_custom(&self, base: &crate::facts::Base) -> anyhow::Result<bool> {
        let mut custom = false;
        base.for_each(Some(self.same_as), None, None, |t| {
            if t[1] != self.same_as && self.is_custom(&t) {
                custom = true;
                return false;
            }
            true
        })?;
        if custom {
            return Ok(true);
        }
        base.for_each(None, None, Some(self.same_as), |t| {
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
fn base_contains(
    base: Option<&crate::facts::Base>,
    memo: &mut crate::facts::Memo,
    t: &Triple,
) -> bool {
    let Some(b) = base else {
        return false;
    };
    if t.iter()
        .any(|&x| sparkles_core::id::Id(x).tag() == sparkles_core::id::Tag::Local)
    {
        return false;
    }
    b.contains_with(memo, t).unwrap_or(false)
}

/// Stream every derived triple (excluding asserted base facts and internal declared
/// relation rows) from `g`, expanding `owl:sameAs` equivalence classes on the fly with
/// `O(1)` extra memory and zero deduplication hash tables.
///
/// Disjointness guarantee: because equivalence classes partition the term universe,
/// distinct canonical triples `(cs, cp, co)` expand to pairwise-disjoint Cartesian
/// products `[cs] x [cp] x [co]`, and distinct equivalence classes expand to
/// pairwise-disjoint `owl:sameAs` cliques.
///
/// The callback returns `Ok(true)` to continue or `Ok(false)` to stop early.
/// Returns the number of emitted derived triples.
pub(crate) fn stream_derived_ids(
    g: &crate::graph::Graph,
    cancel: Option<&std::sync::atomic::AtomicBool>,
    mut sink: impl FnMut(Triple) -> anyhow::Result<bool>,
) -> anyhow::Result<u64> {
    let mut count = 0u64;
    let mut ticks = 0usize;
    let mut check_cancel = || -> anyhow::Result<()> {
        ticks += 1;
        if ticks & 0xFFF == 0
            && cancel.is_some_and(|c| c.load(std::sync::atomic::Ordering::Relaxed))
        {
            anyhow::bail!("reasoning cancelled");
        }
        Ok(())
    };

    let Some(eq) = g.equiv().filter(|e| !e.is_empty()) else {
        for t in g.live_facts() {
            if crate::ir::lower::is_key(t[1]) {
                continue;
            }
            check_cancel()?;
            count += 1;
            if !sink(t)? {
                break;
            }
        }
        return Ok(count);
    };

    let same_as = eq.same_as_id();
    let base = g.base();
    let mut memo = crate::facts::Memo::default();
    let mut stopped = false;

    // Stream 1: live canonical derived triples in `g` (non-`sameAs`, non-relation).
    for t in g.live_facts() {
        let [cs, cp, co] = t;
        if crate::ir::lower::is_key(cp) || cp == same_as {
            continue;
        }
        let ss = eq.members(cs).unwrap_or(std::slice::from_ref(&cs));
        let ps = eq.members(cp).unwrap_or(std::slice::from_ref(&cp));
        let os = eq.members(co).unwrap_or(std::slice::from_ref(&co));
        if ss.len() == 1 && ps.len() == 1 && os.len() == 1 {
            check_cancel()?;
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
                    if cand != t && base_contains(base, &mut memo, &cand) {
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
    let roots = eq.sorted_roots();
    if !stopped && let Some(b) = base {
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
                        if cand == t || base_contains(Some(b), &mut memo, &cand) {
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
            // Tie-break across (s, p, o) guarantees every canonical base triple with >= 1
            // plural root is visited exactly once without a deduplication set.
            let scans = [
                (Some(r), None, None, 0u8),
                (None, Some(r), None, 1u8),
                (None, None, Some(r), 2u8),
            ];
            for (s, p, o, pass) in scans {
                let mut err: Option<anyhow::Error> = None;
                b.for_each_with(&mut scan_memo, s, p, o, |t| {
                    let [cs, cp, co] = t;
                    if cp == same_as {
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

    // Stream 3: `owl:sameAs` equivalence classes.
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
                    if base_contains(base, &mut memo, &cand) {
                        continue;
                    }
                    count += 1;
                    if !sink(cand)? {
                        break 'same;
                    }
                }
            }
        }
    }

    if let Some(b) = base {
        b.add_scans(memo.scans);
    }
    Ok(count)
}

/// Exact number of derived triples that [`stream_derived_ids`] will emit (upper bound when
/// `exact` is false, exact count when `exact` is true).
pub(crate) fn derived_count_upper_bound(g: &crate::graph::Graph) -> usize {
    let Some(eq) = g.equiv().filter(|e| !e.is_empty()) else {
        return g.live();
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
    for r in eq.sorted_roots() {
        let k = eq.class_size(r);
        let pairs = if eq.irreflexive() {
            k.saturating_mul(k.saturating_sub(1))
        } else {
            k.saturating_mul(k)
        };
        total = total.saturating_add(pairs);
    }
    total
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
/// Entailment checks, triple-pattern queries, `owl:differentFrom` / `owl:AllDifferent`
/// inconsistency checks, and streaming expansion operate cleanly at this boundary.
pub struct CompressedClosure {
    pub(crate) graph: crate::graph::Graph,
    pub(crate) terms: Terms,
    pub(crate) report: crate::ReasonReport,
    pub(crate) same_as_id: u64,
    /// Declared last so all graph/term allocations drop before budget credit returns.
    pub(crate) _budget: Arc<Budget>,
}

impl CompressedClosure {
    /// Summary report of the reasoning run (iterations, millis, peak bytes, etc.).
    pub fn report(&self) -> &crate::ReasonReport {
        &self.report
    }

    /// Number of live canonical derived triples held in the derived tier.
    pub fn canonical_derived_len(&self) -> usize {
        self.graph.live()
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

    fn lookup_existing_id(&self, term: &Term) -> Option<u64> {
        self.terms.lookup_id(term)
    }

    /// Whether `a` and `b` are equivalent under `owl:sameAs` (including `eq-ref`,
    /// `eq-sym`, and `eq-trans`) in `O(1)` when compressed.
    pub fn same_as(&self, a: &Term, b: &Term) -> bool {
        if a == b {
            return true;
        }
        let (Some(ia), Some(ib)) = (self.lookup_existing_id(a), self.lookup_existing_id(b)) else {
            return false;
        };
        if let Some(eq) = self.graph.equiv() {
            eq.same_as(ia, ib)
        } else {
            self.graph.contains(&[ia, self.same_as_id, ib])
        }
    }

    /// All terms in `term`'s `owl:sameAs` equivalence class (always includes `term`).
    pub fn equiv_class(&self, term: &Term) -> Vec<Term> {
        let Some(id) = self.lookup_existing_id(term) else {
            return vec![term.clone()];
        };
        if let Some(eq) = self.graph.equiv() {
            let Some(members) = eq.members(id) else {
                return vec![term.clone()];
            };
            members.iter().filter_map(|&m| self.terms.term(m)).collect()
        } else {
            let mut out = vec![term.clone()];
            let mut memo = crate::facts::Memo::default();
            let _ = self
                .graph
                .each_object(&mut memo, id, self.same_as_id, self.graph.len(), |o| {
                    if o != id
                        && let Some(t) = self.terms.term(o)
                    {
                        out.push(t);
                    }
                    Ok(true)
                });
            out
        }
    }

    /// Whether `triple` is entailed (asserted or derived) by the closure, including
    /// `eq-ref`, `eq-sym`, `eq-trans`, and `eq-rep-s/p/o`, in `O(1)` without expanding
    /// equivalence classes.
    pub fn entails(&self, triple: &oxrdf::Triple) -> anyhow::Result<bool> {
        let s_term: Term = triple.subject.clone().into();
        let p_term: Term = triple.predicate.clone().into();
        if triple.predicate.as_str() == OWL_SAME_AS {
            return Ok(self.same_as(&s_term, &triple.object));
        }
        let (Some(s), Some(p), Some(o)) = (
            self.lookup_existing_id(&s_term),
            self.lookup_existing_id(&p_term),
            self.lookup_existing_id(&triple.object),
        ) else {
            return Ok(false);
        };
        let canon = self.graph.equiv_canonical([s, p, o]);
        Ok(self.graph.contains(&canon))
    }

    /// Query all entailed triples (asserted and derived) matching `(s, p, o)` via
    /// canonical rewriting and lazy equivalence-class expansion of unbound positions.
    pub fn query_pattern(
        &self,
        s: Option<&Term>,
        p: Option<&Term>,
        o: Option<&Term>,
    ) -> anyhow::Result<Vec<oxrdf::Triple>> {
        let mut out = Vec::new();
        let resolve = |opt: Option<&Term>| -> Option<Option<u64>> {
            match opt {
                None => Some(None),
                Some(t) => self.lookup_existing_id(t).map(Some),
            }
        };
        let (Some(sid), Some(pid), Some(oid)) = (resolve(s), resolve(p), resolve(o)) else {
            return Ok(out);
        };
        let push_decoded = |out: &mut Vec<oxrdf::Triple>, [si, pi, oi]: Triple| {
            let (Some(st), Some(Term::NamedNode(pt)), Some(ot)) = (
                self.terms.term(si),
                self.terms.term(pi),
                self.terms.term(oi),
            ) else {
                return;
            };
            let subj = match st {
                Term::NamedNode(n) => oxrdf::NamedOrBlankNode::NamedNode(n),
                Term::BlankNode(b) => oxrdf::NamedOrBlankNode::BlankNode(b),
                _ => return,
            };
            out.push(oxrdf::Triple::new(subj, pt, ot));
        };

        let Some(eq) = self.graph.equiv() else {
            // Uncompressed fallback path: query base + derived directly.
            let mut seen: FxHashSet<Triple> = FxHashSet::default();
            if let Some(base) = self.graph.base() {
                base.for_each(sid, pid, oid, |t| {
                    if seen.insert(t) {
                        push_decoded(&mut out, t);
                    }
                    true
                })?;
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
                if crate::ir::lower::is_key(t[1]) {
                    continue;
                }
                if sid.is_none_or(|x| x == t[0])
                    && pid.is_none_or(|x| x == t[1])
                    && oid.is_none_or(|x| x == t[2])
                    && seen.insert(t)
                {
                    push_decoded(&mut out, t);
                }
            }
            return Ok(out);
        };

        // Special fast path when predicate is bound to `owl:sameAs`.
        if pid == Some(self.same_as_id) {
            let irr = eq.irreflexive();
            match (sid, oid) {
                (Some(x), Some(y)) => {
                    if eq.same_as(x, y)
                        && (!irr || x != y || self.graph.contains(&[x, self.same_as_id, y]))
                    {
                        push_decoded(&mut out, [x, self.same_as_id, y]);
                    }
                }
                (Some(x), None) => {
                    if let Some(ms) = eq.members(x) {
                        for &y in ms {
                            if !irr || y != x || self.graph.contains(&[x, self.same_as_id, y]) {
                                push_decoded(&mut out, [x, self.same_as_id, y]);
                            }
                        }
                    } else if self.graph.contains(&[x, self.same_as_id, x]) {
                        push_decoded(&mut out, [x, self.same_as_id, x]);
                    }
                }
                (None, Some(y)) => {
                    if let Some(ms) = eq.members(y) {
                        for &x in ms {
                            if !irr || x != y || self.graph.contains(&[x, self.same_as_id, y]) {
                                push_decoded(&mut out, [x, self.same_as_id, y]);
                            }
                        }
                    } else if self.graph.contains(&[y, self.same_as_id, y]) {
                        push_decoded(&mut out, [y, self.same_as_id, y]);
                    }
                }
                (None, None) => {
                    for r in eq.sorted_roots() {
                        if let Some(ms) = eq.members(r) {
                            for &x in ms {
                                for &y in ms {
                                    if !irr || x != y {
                                        push_decoded(&mut out, [x, self.same_as_id, y]);
                                    }
                                }
                            }
                        }
                    }
                }
            }
            return Ok(out);
        }

        // Canonical lookup for non-`sameAs` (or unbound predicate) patterns.
        let cs = sid.map(|x| eq.rep(x));
        let cp = pid.map(|x| eq.rep(x));
        let co = oid.map(|x| eq.rep(x));
        let mut canon_hits: FxHashSet<Triple> = FxHashSet::default();
        if let Some(base) = self.graph.base() {
            base.for_each(cs, cp, co, |t| {
                if self.graph.base_triple_visible(&t) {
                    canon_hits.insert(t);
                }
                true
            })?;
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
            if crate::ir::lower::is_key(t[1]) || t[1] == self.same_as_id {
                continue;
            }
            if cs.is_none_or(|x| x == t[0])
                && cp.is_none_or(|x| x == t[1])
                && co.is_none_or(|x| x == t[2])
            {
                canon_hits.insert(t);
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
                        push_decoded(&mut out, [x, y, z]);
                    }
                }
            }
        }
        // If predicate was unbound, also include matching `owl:sameAs` pairs.
        if pid.is_none() {
            let same_term = Term::NamedNode(oxrdf::NamedNode::new_unchecked(OWL_SAME_AS));
            out.extend(self.query_pattern(s, Some(&same_term), o)?);
        }
        Ok(out)
    }

    /// Detect `owl:sameAs` inconsistencies (`eq-diff1`, `eq-diff2`, `eq-diff3`) in `O(N)`
    /// directly over the Union-Find equivalence table without expanding `owl:sameAs` cliques.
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
        let same_ids = |a: u64, b: u64| {
            if let Some(eq) = self.graph.equiv() {
                eq.same_as(a, b)
            } else {
                a == b || self.graph.contains(&[a, self.same_as_id, b])
            }
        };

        // 1. eq-diff1: ?x owl:differentFrom ?y with same_as(?x, ?y)
        if let Some(df) = diff_from {
            let mut seen: FxHashSet<(u64, u64)> = FxHashSet::default();
            if let Some(base) = self.graph.base() {
                base.for_each(None, Some(df), None, |t| {
                    if same_ids(t[0], t[2])
                        && seen.insert((rep(t[0]), rep(t[2])))
                        && let (Some(x), Some(y)) = (self.terms.term(t[0]), self.terms.term(t[2]))
                    {
                        conflicts.push(SameAsConflict::DifferentFrom { x, y });
                    }
                    true
                })?;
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
                    && same_ids(t[0], t[2])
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
                        ) else {
                            continue;
                        };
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
        stream_derived_ids(&self.graph, None, |t| {
            if !self.terms.valid(&t) {
                return Ok(true);
            }
            let (Some(s), Some(Term::NamedNode(p)), Some(o)) = (
                self.terms.term(t[0]),
                self.terms.term(t[1]),
                self.terms.term(t[2]),
            ) else {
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

    /// Materialize all valid RDF derived triples into a `Vec<Triple>`.
    /// For huge `owl:sameAs` cliques, prefer [`entails`](Self::entails),
    /// [`query_pattern`](Self::query_pattern), [`check_sameas_inconsistencies`](Self::check_sameas_inconsistencies),
    /// or [`stream_derived`](Self::stream_derived).
    pub fn expand_derived(&self) -> anyhow::Result<Vec<oxrdf::Triple>> {
        let mut out = Vec::new();
        self.stream_derived(|t| {
            out.push(t);
            Ok(true)
        })?;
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
}
