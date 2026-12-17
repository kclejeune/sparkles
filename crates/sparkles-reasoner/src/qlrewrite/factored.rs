//! Factored multi-atom OWL 2 QL rewriting with arena-backed interned choice sets and
//! in-place algebra lowering.
//!
//! Instead of enumerating the Cartesian product of independent single-atom rewrites,
//! this module:
//! 1. Memoizes one-atom TBox closures by canonical atom template and endpoint eligibility
//!    (keeping `T::Free` occurrence-local and auxiliary roles until saturation finishes).
//! 2. Separates independent factors from coupled components before entering the coupled
//!    worklist using an inverted index of reachable atom signatures and interface checks.
//! 3. Runs an arena-backed, ID-based choice-set worklist only on coupled components,
//!    applying unifications and reflexive transitions only to the choices they consume
//!    and never enumerating untouched independent factors.
//! 4. Applies witness suppression (via [`super::prune::MaskIndex`]) within each
//!    independent factor and within each coupled component before joining factors.
//! 5. Lowers choices in place using `VALUES` for identical triple shapes, balanced local
//!    `UNION` for heterogeneous shapes, `Rd` datatype filters inside their own
//!    alternatives, constant property-function predicates, `read_in`, and `Assign`.

use super::prune::{self, MaskIndex, admit_hashmap_reserve};
use super::{
    Atom, Basic, Bgp, Cq, FILTER_BYTES, FRESH_NAME_BYTES, INDIVIDUALS_BYTES, Outcome, Rewriter,
    Role, T, Tbox, admit_hashset_insert, admit_vec_push, datatype_filter, find, individuals,
    read_in,
};
use oxrdf::{NamedNode, Term, Variable};
use rustc_hash::{FxHashMap, FxHashSet};
use spargebra::algebra::{Expression, GraphPattern};
use spargebra::term::{GroundTerm, NamedNodePattern, TermPattern, TriplePattern};
use sparkles_core::error::Result;
use sparkles_core::index::Perm;
use std::collections::BTreeMap;
use std::sync::Arc;

/// Canonical term placeholder for memoized one-atom TBox closures.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
enum Slot {
    S,
    O,
    Free,
}

/// Template atom parameterized by [`Slot`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
enum TAtom {
    C(u32, Slot),
    R(u32, Slot, Slot),
    Top(Slot),
    Rd(u32, Slot, u32),
}

/// Memoization key for one-atom TBox saturation.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct ClosureKey {
    seed: TAtom,
    s_unbound: bool,
    o_unbound: bool,
}

/// Memoized one-atom closure result (retaining auxiliary roles and `Slot::Free`).
struct ClosureEntry {
    atoms: Vec<TAtom>,
    /// Whether any reachable `TAtom::R(p, a, b)` has `p` reflexive with `a != b` and neither `Free`.
    has_coupled_reflexive: bool,
}

/// Budget-charged memo table for one-atom TBox closures.
struct OneAtomMemo<'a> {
    tbox: &'a Tbox,
    entries: FxHashMap<ClosureKey, ClosureEntry>,
    map_charged: usize,
    entries_charged: usize,
}

impl<'a> OneAtomMemo<'a> {
    fn new(tbox: &'a Tbox) -> Self {
        Self {
            tbox,
            entries: FxHashMap::default(),
            map_charged: 0,
            entries_charged: 0,
        }
    }

    fn key_and_binding(atom: Atom, s_unbound: bool, o_unbound: bool) -> (ClosureKey, T, T) {
        match atom {
            Atom::C(c, x) => (
                ClosureKey {
                    seed: TAtom::C(c, if x == T::Free { Slot::Free } else { Slot::S }),
                    s_unbound: x != T::Free && s_unbound,
                    o_unbound: false,
                },
                x,
                T::Free,
            ),
            Atom::Rd(p, x, d) => (
                ClosureKey {
                    seed: TAtom::Rd(p, if x == T::Free { Slot::Free } else { Slot::S }, d),
                    s_unbound: x != T::Free && s_unbound,
                    o_unbound: false,
                },
                x,
                T::Free,
            ),
            Atom::Top(x) => (
                ClosureKey {
                    seed: TAtom::Top(if x == T::Free { Slot::Free } else { Slot::S }),
                    s_unbound: false,
                    o_unbound: false,
                },
                x,
                T::Free,
            ),
            Atom::R(p, s, o) => {
                if s == o && s != T::Free {
                    // Same non-free term in both positions: neither endpoint is unbound.
                    (
                        ClosureKey {
                            seed: TAtom::R(p, Slot::S, Slot::S),
                            s_unbound: false,
                            o_unbound: false,
                        },
                        s,
                        s,
                    )
                } else {
                    let s_slot = if s == T::Free { Slot::Free } else { Slot::S };
                    let o_slot = if o == T::Free { Slot::Free } else { Slot::O };
                    (
                        ClosureKey {
                            seed: TAtom::R(p, s_slot, o_slot),
                            s_unbound: s != T::Free && s_unbound,
                            o_unbound: o != T::Free && o_unbound,
                        },
                        s,
                        o,
                    )
                }
            }
        }
    }

    fn get_or_compute(
        &mut self,
        key: ClosureKey,
        bgp: &Bgp<'_>,
        stop: &dyn Fn() -> Result<()>,
        held: &mut crate::budget::Held,
    ) -> Result<&ClosureEntry> {
        if self.entries.contains_key(&key) {
            return Ok(&self.entries[&key]);
        }
        let mut seen: FxHashSet<TAtom> = FxHashSet::default();
        let mut queue: Vec<TAtom> = Vec::new();
        let mut seen_charged = 0usize;
        let mut queue_charged = 0usize;
        let mut steps = 0usize;

        admit_hashset_insert(&mut seen, key.seed, held, &mut seen_charged)?;
        admit_vec_push(&mut queue, key.seed, held, &mut queue_charged)?;

        let slot_eligible = |sl: Slot| match sl {
            Slot::Free => true,
            Slot::S => key.s_unbound,
            Slot::O => key.o_unbound,
        };

        let push_atom = |a: TAtom,
                         seen: &mut FxHashSet<TAtom>,
                         queue: &mut Vec<TAtom>,
                         seen_charged: &mut usize,
                         queue_charged: &mut usize,
                         held: &mut crate::budget::Held,
                         steps: &mut usize|
         -> Result<()> {
            *steps += 1;
            if (*steps).is_multiple_of(256) {
                stop()?;
            }
            if matches!(a, TAtom::R(p, ..) | TAtom::Rd(p, ..) if bgp.registered(p)) {
                return Ok(());
            }
            if admit_hashset_insert(seen, a, held, seen_charged)? {
                admit_vec_push(queue, a, held, queue_charged)?;
            }
            Ok(())
        };

        let from_basic = |b: Basic, x: Slot| -> TAtom {
            match b {
                Basic::Class(c) => TAtom::C(c, x),
                Basic::Exists(Role { p, inv: false }) => TAtom::R(p, x, Slot::Free),
                Basic::Exists(Role { p, inv: true }) => TAtom::R(p, Slot::Free, x),
                Basic::DataExists(p, d) => TAtom::Rd(p, x, d),
                Basic::Top => TAtom::Top(x),
            }
        };

        let mut has_coupled_reflexive = false;
        let t = self.tbox;

        while let Some(cur) = queue.pop() {
            steps += 1;
            if steps.is_multiple_of(256) {
                stop()?;
            }
            match cur {
                TAtom::C(c, x) => {
                    for &b in t.concepts.get(&Basic::Class(c)).into_iter().flatten() {
                        push_atom(
                            from_basic(b, x),
                            &mut seen,
                            &mut queue,
                            &mut seen_charged,
                            &mut queue_charged,
                            held,
                            &mut steps,
                        )?;
                    }
                }
                TAtom::Rd(p, x, d) => {
                    for &r in t.roles.get(&p).into_iter().flatten() {
                        if !r.inv {
                            push_atom(
                                TAtom::Rd(r.p, x, d),
                                &mut seen,
                                &mut queue,
                                &mut seen_charged,
                                &mut queue_charged,
                                held,
                                &mut steps,
                            )?;
                        }
                    }
                    for &b in t
                        .concepts
                        .get(&Basic::DataExists(p, d))
                        .into_iter()
                        .flatten()
                    {
                        push_atom(
                            from_basic(b, x),
                            &mut seen,
                            &mut queue,
                            &mut seen_charged,
                            &mut queue_charged,
                            held,
                            &mut steps,
                        )?;
                    }
                    for &narrow in t.narrower.get(&(p, d)).into_iter().flatten() {
                        for &b in t
                            .concepts
                            .get(&Basic::DataExists(p, narrow))
                            .into_iter()
                            .flatten()
                        {
                            push_atom(
                                from_basic(b, x),
                                &mut seen,
                                &mut queue,
                                &mut seen_charged,
                                &mut queue_charged,
                                held,
                                &mut steps,
                            )?;
                        }
                    }
                }
                TAtom::Top(_) => {}
                TAtom::R(p, s, o) => {
                    for &r in t.roles.get(&p).into_iter().flatten() {
                        let next = if r.inv {
                            TAtom::R(r.p, o, s)
                        } else {
                            TAtom::R(r.p, s, o)
                        };
                        push_atom(
                            next,
                            &mut seen,
                            &mut queue,
                            &mut seen_charged,
                            &mut queue_charged,
                            held,
                            &mut steps,
                        )?;
                    }
                    if slot_eligible(o) {
                        let e = Basic::Exists(Role { p, inv: false });
                        for &b in t.concepts.get(&e).into_iter().flatten() {
                            push_atom(
                                from_basic(b, s),
                                &mut seen,
                                &mut queue,
                                &mut seen_charged,
                                &mut queue_charged,
                                held,
                                &mut steps,
                            )?;
                        }
                    }
                    if slot_eligible(s) {
                        let e = Basic::Exists(Role { p, inv: true });
                        for &b in t.concepts.get(&e).into_iter().flatten() {
                            push_atom(
                                from_basic(b, o),
                                &mut seen,
                                &mut queue,
                                &mut seen_charged,
                                &mut queue_charged,
                                held,
                                &mut steps,
                            )?;
                        }
                    }
                    if t.reflexive.contains(&p) {
                        if s == o || s == Slot::Free || o == Slot::Free {
                            let merged = if s == Slot::Free { o } else { s };
                            push_atom(
                                TAtom::Top(merged),
                                &mut seen,
                                &mut queue,
                                &mut seen_charged,
                                &mut queue_charged,
                                held,
                                &mut steps,
                            )?;
                        } else {
                            has_coupled_reflexive = true;
                        }
                    }
                }
            }
        }

        drop(queue);
        held.shrink(queue_charged);

        let atoms_bytes = seen.len().saturating_mul(size_of::<TAtom>());
        held.try_grow(atoms_bytes)
            .map_err(|e| crate::query::memory_error(e, "the OWL 2 QL rewriting"))?;
        let mut atoms: Vec<TAtom> = seen.into_iter().collect();
        held.shrink(seen_charged);
        atoms.sort_unstable();
        let actual_bytes = atoms.capacity().saturating_mul(size_of::<TAtom>());
        if actual_bytes > atoms_bytes {
            held.try_grow(actual_bytes - atoms_bytes)
                .map_err(|e| crate::query::memory_error(e, "the OWL 2 QL rewriting"))?;
        } else {
            held.shrink(atoms_bytes - actual_bytes);
        }

        admit_hashmap_reserve(&mut self.entries, held, &mut self.map_charged)?;
        self.entries_charged = self.entries_charged.saturating_add(actual_bytes);
        self.entries.insert(
            key,
            ClosureEntry {
                atoms,
                has_coupled_reflexive,
            },
        );
        Ok(&self.entries[&key])
    }

    /// Instantiate the memoized one-atom closure of `atom` into concrete [`Atom`]s.
    /// Returns `(atoms, has_coupled_reflexive)`.
    #[allow(clippy::too_many_arguments)]
    fn expand_atom(
        &mut self,
        atom: Atom,
        s_unbound: bool,
        o_unbound: bool,
        bgp: &Bgp<'_>,
        stop: &dyn Fn() -> Result<()>,
        held: &mut crate::budget::Held,
        out: &mut Vec<Atom>,
        out_charged: &mut usize,
    ) -> Result<bool> {
        let (key, s_term, o_term) = Self::key_and_binding(atom, s_unbound, o_unbound);
        let entry = self.get_or_compute(key, bgp, stop, held)?;
        let map_slot = |sl: Slot| match sl {
            Slot::S => s_term,
            Slot::O => o_term,
            Slot::Free => T::Free,
        };
        out.clear();
        let mut steps = 0usize;
        for &ta in &entry.atoms {
            steps += 1;
            if steps.is_multiple_of(256) {
                stop()?;
            }
            let a = match ta {
                TAtom::C(c, x) => Atom::C(c, map_slot(x)),
                TAtom::R(p, s, o) => Atom::R(p, map_slot(s), map_slot(o)),
                TAtom::Top(x) => Atom::Top(map_slot(x)),
                TAtom::Rd(p, x, d) => Atom::Rd(p, map_slot(x), d),
            };
            admit_vec_push(out, a, held, out_charged)?;
        }
        out.sort_unstable();
        out.dedup();
        // A coupled reflexive only fires if `(s_term, o_term)` can actually unify.
        let coupled_refl =
            entry.has_coupled_reflexive && bgp.unify_binds(&[], &[(s_term, o_term)]).is_some();
        Ok(coupled_refl)
    }
}

/// Interned ID of a mask-homogeneous choice set stored in [`FactoredArena`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(super) struct ChoiceSetId(u32);

/// A mask-homogeneous disjunction of single-atom alternatives.
/// Every atom in `atoms` binds the exact same sorted set of variables `vars`.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct ChoiceSet {
    atoms: Vec<Atom>,
    vars: Vec<u32>,
    has_top: bool,
    /// A negative intersection proves that no pair can reduce. Collisions
    /// only cost a walk of the sorted alternatives.
    heads: u64,
}

impl ChoiceSet {
    fn from_sorted_atoms(atoms: Vec<Atom>, stop: &dyn Fn() -> Result<()>) -> Result<Self> {
        let mut vars = Vec::new();
        if let Some(first) = atoms.first() {
            for t in first.terms() {
                if let T::Var(v) = t {
                    vars.push(v);
                }
            }
            vars.sort_unstable();
            vars.dedup();
        }
        let mut has_top = false;
        let mut heads = 0u64;
        for (i, a) in atoms.iter().enumerate() {
            if i > 0 && i.is_multiple_of(256) {
                stop()?;
            }
            match *a {
                Atom::C(c, _) => heads |= 1 << (c % 32),
                Atom::R(p, ..) => heads |= 1 << (32 + p % 32),
                Atom::Top(_) => has_top = true,
                Atom::Rd(..) => {}
            }
        }
        Ok(Self {
            atoms,
            vars,
            has_top,
            heads,
        })
    }

    fn heap_bytes(&self) -> usize {
        self.atoms
            .capacity()
            .saturating_mul(size_of::<Atom>())
            .saturating_add(self.vars.capacity().saturating_mul(size_of::<u32>()))
    }
}

/// A factored conjunction: a sorted, deduplicated vector of interned choice-set IDs plus
/// canonical variable bindings from unification.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct FConj {
    slots: Vec<ChoiceSetId>,
    binds: Vec<(u32, T)>,
}

impl FConj {
    fn heap_bytes(&self) -> usize {
        self.slots
            .capacity()
            .saturating_mul(size_of::<ChoiceSetId>())
            .saturating_add(self.binds.capacity().saturating_mul(size_of::<(u32, T)>()))
            .saturating_add(size_of::<FConj>())
    }
}

/// Arena storing interned [`ChoiceSet`]s for one BGP rewriting.
struct ChoiceArena {
    sets: Vec<ChoiceSet>,
    intern: FxHashMap<Vec<Atom>, ChoiceSetId>,
    sets_charged: usize,
    intern_charged: usize,
    payload_charged: usize,
}

impl ChoiceArena {
    fn new() -> Self {
        Self {
            sets: Vec::new(),
            intern: FxHashMap::default(),
            sets_charged: 0,
            intern_charged: 0,
            payload_charged: 0,
        }
    }

    fn get(&self, id: ChoiceSetId) -> &ChoiceSet {
        &self.sets[id.0 as usize]
    }

    /// Intern a sorted, deduplicated list of mask-homogeneous atoms.
    fn intern_sorted(
        &mut self,
        atoms: Vec<Atom>,
        held: &mut crate::budget::Held,
        stop: &dyn Fn() -> Result<()>,
    ) -> Result<ChoiceSetId> {
        if let Some(&id) = self.intern.get(&atoms) {
            return Ok(id);
        }
        let cs = ChoiceSet::from_sorted_atoms(atoms, stop)?;
        let id = ChoiceSetId(self.sets.len() as u32);
        let key_bytes = cs.atoms.len().saturating_mul(size_of::<Atom>());
        let payload = cs.heap_bytes().saturating_add(key_bytes);
        held.try_grow(payload)
            .map_err(|e| crate::query::memory_error(e, "the OWL 2 QL rewriting"))?;
        self.payload_charged = self.payload_charged.saturating_add(payload);
        admit_hashmap_reserve(&mut self.intern, held, &mut self.intern_charged)?;
        let key = cs.atoms.clone();
        admit_vec_push(&mut self.sets, cs, held, &mut self.sets_charged)?;
        self.intern.insert(key, id);
        Ok(id)
    }
}

/// Sorted variable list of a single atom.
fn atom_vars(a: Atom) -> Vec<u32> {
    let mut vars = Vec::with_capacity(2);
    for t in a.terms() {
        if let T::Var(v) = t {
            vars.push(v);
        }
    }
    vars.sort_unstable();
    vars.dedup();
    vars
}

/// Fill `out` with the sorted, deduplicated bound variables of `conj`.
fn fill_bound_vars_fconj(conj: &FConj, arena: &ChoiceArena, out: &mut Vec<u32>) {
    out.clear();
    for &cs_id in &conj.slots {
        out.extend_from_slice(&arena.get(cs_id).vars);
    }
    out.sort_unstable();
    out.dedup();
    let atom_var_count = out.len();
    for &(v, t) in &conj.binds {
        match t {
            T::Const(_) => out.push(v),
            T::Var(w) if out[..atom_var_count].binary_search(&w).is_ok() => out.push(v),
            _ => {}
        }
    }
    out.sort_unstable();
    out.dedup();
}

/// Reachable atom signature key for the inverted index used in factor separation.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum SigKey {
    Class(u32),
    Role(u32),
}

struct UnionFind {
    parent: Vec<usize>,
}

impl UnionFind {
    fn new(n: usize) -> Self {
        Self {
            parent: (0..n).collect(),
        }
    }

    fn find(&mut self, mut x: usize) -> usize {
        while self.parent[x] != x {
            self.parent[x] = self.parent[self.parent[x]];
            x = self.parent[x];
        }
        x
    }

    fn union(&mut self, a: usize, b: usize) {
        let ra = self.find(a);
        let rb = self.find(b);
        if ra != rb {
            if ra < rb {
                self.parent[rb] = ra;
            } else {
                self.parent[ra] = rb;
            }
        }
    }
}

/// One saturated component of a BGP: a set of surviving irreducible [`FConj`]s
/// (sharing `arena`), ready for per-component witness suppression and in-place lowering.
struct ComponentResult {
    conjs: Vec<FConj>,
}

/// A rendered branch (one [`FConj`] lowered to algebra), with metadata for admission
/// accounting and snapshot-based witness check estimation.
struct RenderedConj {
    pattern: GraphPattern,
    bytes: usize,
    /// Estimated cardinality from snapshot statistics (`None` if unestimatable).
    estimate: Option<f64>,
    /// Number of irreducible alternative units this conjunction contributes.
    units: usize,
}

/// Combine non-empty alternatives into a balanced binary `UNION` tree (`O(log m)` depth).
pub(super) fn balanced_union(mut ps: Vec<GraphPattern>) -> Option<GraphPattern> {
    if ps.is_empty() {
        return None;
    }
    while ps.len() > 1 {
        let mut next = Vec::with_capacity(ps.len().div_ceil(2));
        let mut it = ps.into_iter();
        while let Some(l) = it.next() {
            if let Some(r) = it.next() {
                next.push(GraphPattern::Union {
                    left: Box::new(l),
                    right: Box::new(r),
                });
            } else {
                next.push(l);
            }
        }
        ps = next;
    }
    ps.pop()
}

/// Partition atoms of `q0` (already normalized/deduplicated) into independent single-atom
/// factors and coupled components.
struct FactorPartition {
    /// Each component holds sorted atom indices into `q0.atoms`.
    components: Vec<Vec<usize>>,
    /// Per-atom one-atom closure computed with `q0`'s initial unbound variables.
    init_closures: Vec<Vec<Atom>>,
    /// Whether atom `i` has a coupled reflexive transition (`R(p, s, o)` with `s != o`).
    has_coupled_reflexive: Vec<bool>,
}

fn partition_factors(
    bgp: &Bgp<'_>,
    q0: &Cq,
    rw: &Rewriter<'_>,
    iri: IriTable<'_>,
    memo: &mut OneAtomMemo<'_>,
    stop: &dyn Fn() -> Result<()>,
    held: &mut crate::budget::Held,
) -> Result<FactorPartition> {
    let n = q0.atoms.len();
    let unbound = bgp.unbound_terms(q0);
    let mut init_closures: Vec<Vec<Atom>> = Vec::with_capacity(n);
    let mut has_coupled_reflexive: Vec<bool> = Vec::with_capacity(n);
    let mut closures_charged = 0usize;
    let mut atom_var_lists: Vec<Vec<u32>> = Vec::with_capacity(n);
    let mut var_to_atoms: FxHashMap<u32, Vec<usize>> = FxHashMap::default();

    for (i, &a) in q0.atoms.iter().enumerate() {
        stop()?;
        let (s_unbound, o_unbound) = match a {
            Atom::R(_, s, o) => (unbound.contains(&s), unbound.contains(&o)),
            Atom::C(_, x) | Atom::Rd(_, x, _) => (unbound.contains(&x), false),
            Atom::Top(_) => (false, false),
        };
        let mut cls = Vec::new();
        let mut cls_charged = 0usize;
        let coupled_refl = memo.expand_atom(
            a,
            s_unbound,
            o_unbound,
            bgp,
            stop,
            held,
            &mut cls,
            &mut cls_charged,
        )?;
        closures_charged = closures_charged.saturating_add(cls_charged);
        init_closures.push(cls);
        has_coupled_reflexive.push(coupled_refl);

        let vars = atom_vars(a);
        for &v in &vars {
            var_to_atoms.entry(v).or_default().push(i);
        }
        atom_var_lists.push(vars);
    }

    let mut uf = UnionFind::new(n);
    let mut steps = 0usize;

    // Rule 1: Any non-distinguished variable shared by >= 2 atoms couples those atoms
    // (reducing occurrences via `reduce` can unlock existentials).
    for (&v, list) in &var_to_atoms {
        steps += 1;
        if steps.is_multiple_of(256) {
            stop()?;
        }
        if !bgp.vars[v as usize].1 && list.len() > 1 {
            let first = list[0];
            for &other in &list[1..] {
                uf.union(first, other);
            }
        }
    }

    // Rule 2: Coupled reflexive transitions produce substitutions on `vars(a_i)`, coupling
    // atom `i` with every atom sharing any variable with it. Property-function atoms must
    // also remain in the same component as atoms binding their subject/object variables.
    for (i, &refl) in has_coupled_reflexive.iter().enumerate() {
        let has_pf = init_closures[i].iter().any(|a| match *a {
            Atom::R(p, ..) | Atom::Rd(p, ..) if !bgp.tbox.is_aux(p) => {
                rw.is_property_function(iri.get(p))
            }
            _ => false,
        });
        if refl || has_pf {
            for &v in &atom_var_lists[i] {
                if let Some(list) = var_to_atoms.get(&v) {
                    for &other in list {
                        uf.union(i, other);
                    }
                }
            }
        }
    }

    // Rule 3: `Atom::Top(T::Var(v))` interacts with any atom mentioning `v` through
    // `names_individual` elimination and `unnamed_witness`.
    for (i, cls) in init_closures.iter().enumerate() {
        for &a in cls {
            steps += 1;
            if steps.is_multiple_of(256) {
                stop()?;
            }
            if let Atom::Top(T::Var(v)) = a
                && let Some(list) = var_to_atoms.get(&v)
            {
                for &other in list {
                    uf.union(i, other);
                }
            }
        }
    }

    // Rule 4: Inverted index of reachable atom signatures (`C(c, _)`, `R(p, _, _)`).
    // Over-approximate auxiliary-role interactions whenever two atoms sharing a reachable
    // auxiliary role also involve non-distinguished variables, and ensure shared interface
    // variables remain bound on every surviving alternative.
    let mut sig_index: FxHashMap<SigKey, Vec<usize>> = FxHashMap::default();
    let mut sig_map_charged = 0usize;
    let mut sig_vec_charged = 0usize;
    let mut atom_has_nondist: Vec<bool> = Vec::with_capacity(n);
    for (i, cls) in init_closures.iter().enumerate() {
        let has_nd = atom_var_lists[i].iter().any(|&v| !bgp.vars[v as usize].1);
        atom_has_nondist.push(has_nd);
        let mut seen_sigs: FxHashSet<SigKey> = FxHashSet::default();
        for &a in cls {
            steps += 1;
            if steps.is_multiple_of(256) {
                stop()?;
            }
            let key = match a {
                Atom::C(c, _) => SigKey::Class(c),
                Atom::R(p, _, _) => SigKey::Role(p),
                Atom::Top(_) | Atom::Rd(..) => continue,
            };
            if seen_sigs.insert(key) {
                if let Some(list) = sig_index.get_mut(&key) {
                    admit_vec_push(list, i, held, &mut sig_vec_charged)?;
                } else {
                    admit_hashmap_reserve(&mut sig_index, held, &mut sig_map_charged)?;
                    held.try_grow(size_of::<usize>())
                        .map_err(|e| crate::query::memory_error(e, "the OWL 2 QL rewriting"))?;
                    sig_vec_charged = sig_vec_charged.saturating_add(size_of::<usize>());
                    sig_index.insert(key, vec![i]);
                }
            }
        }
    }
    for (key, list) in &sig_index {
        steps += 1;
        if steps.is_multiple_of(256) {
            stop()?;
        }
        if list.len() <= 1 {
            continue;
        }
        if let SigKey::Role(p) = *key
            && bgp.tbox.is_aux(p)
        {
            // Couple atoms in this auxiliary role's posting list that carry non-distinguished
            // variables so qualified existentials can unify across them.
            let mut prev_nd: Option<usize> = None;
            for &i in list {
                if atom_has_nondist[i] {
                    if let Some(p_idx) = prev_nd {
                        uf.union(p_idx, i);
                    } else {
                        prev_nd = Some(i);
                    }
                }
            }
        }
    }
    drop(sig_index);
    held.shrink(sig_map_charged.saturating_add(sig_vec_charged));

    // Defensive interface invariant: any variable shared across two components must remain
    // present in every non-auxiliary alternative of each atom mentioning it.
    for (&v, list) in &var_to_atoms {
        steps += 1;
        if steps.is_multiple_of(256) {
            stop()?;
        }
        if list.len() <= 1 {
            continue;
        }
        let mut drops_v = false;
        for &i in list {
            for &a in &init_closures[i] {
                steps += 1;
                if steps.is_multiple_of(256) {
                    stop()?;
                }
                if matches!(a, Atom::R(p, ..) if bgp.tbox.is_aux(p)) {
                    continue;
                }
                if !a.terms().any(|t| t == T::Var(v)) {
                    drops_v = true;
                    break;
                }
            }
            if drops_v {
                break;
            }
        }
        if drops_v {
            let first = list[0];
            for &other in &list[1..] {
                uf.union(first, other);
            }
        }
    }

    let mut comp_map: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
    for i in 0..n {
        comp_map.entry(uf.find(i)).or_default().push(i);
    }
    let components: Vec<Vec<usize>> = comp_map.into_values().collect();
    let _ = closures_charged;
    Ok(FactorPartition {
        components,
        init_closures,
        has_coupled_reflexive,
    })
}

/// Whether `a` is an unsatisfiable `Top(Literal)` or auxiliary property atom.
fn is_unrenderable(bgp: &Bgp<'_>, a: Atom) -> bool {
    match a {
        Atom::R(p, ..) => bgp.tbox.is_aux(p),
        Atom::Top(T::Const(c)) => !matches!(bgp.consts[c as usize], Term::NamedNode(_)),
        Atom::C(..) | Atom::Rd(..) | Atom::Top(_) => false,
    }
}

/// Whether `a` is an unconditional tautology (`Top(Free)` or `Top(NamedNode)`).
fn is_tautology(bgp: &Bgp<'_>, a: Atom) -> bool {
    match a {
        Atom::Top(T::Free) => true,
        Atom::Top(T::Const(c)) => matches!(bgp.consts[c as usize], Term::NamedNode(_)),
        _ => false,
    }
}

/// Saturate an independent single-atom factor (`comp.len() == 1` and no coupled reflexive)
/// in O(m) without entering the coupled worklist.
fn saturate_independent_factor(
    bgp: &Bgp<'_>,
    atom_idx: usize,
    init_closure: &[Atom],
    arena: &mut ChoiceArena,
    stop: &dyn Fn() -> Result<()>,
    held: &mut crate::budget::Held,
) -> Result<ComponentResult> {
    let mut by_mask: BTreeMap<Vec<u32>, Vec<Atom>> = BTreeMap::new();
    let mut empty_tautology = false;
    let mut steps = 0usize;

    for &a in init_closure {
        steps += 1;
        if steps.is_multiple_of(256) {
            stop()?;
        }
        if is_unrenderable(bgp, a) {
            continue;
        }
        if is_tautology(bgp, a) {
            empty_tautology = true;
            continue;
        }
        if let Atom::Top(T::Var(v)) = a
            && !bgp.vars[v as usize].1
        {
            // Lone non-distinguished `Top(Var(v))` also admits the unnamed-individual branch.
            empty_tautology = true;
        }
        let mask = atom_vars(a);
        by_mask.entry(mask).or_default().push(a);
    }

    let _ = atom_idx;
    let mut conjs = Vec::with_capacity(by_mask.len() + usize::from(empty_tautology));
    if empty_tautology {
        // The empty conjunction `[]` (mask `[]`) strictly subsumes any non-empty atom with mask `[]`.
        by_mask.remove(&Vec::new());
        conjs.push(FConj {
            slots: Vec::new(),
            binds: Vec::new(),
        });
    }
    for (_mask, mut atoms) in by_mask {
        atoms.sort_unstable();
        atoms.dedup();
        let cs_id = arena.intern_sorted(atoms, held, stop)?;
        conjs.push(FConj {
            slots: vec![cs_id],
            binds: Vec::new(),
        });
    }
    Ok(ComponentResult { conjs })
}

/// Clean a choice set by stripping auxiliary roles and unsatisfiable `Top(Literal)`,
/// returning `Ok(None)` if empty, `Ok(Some(None))` if tautological, or `Ok(Some(Some(cs_id)))`.
fn clean_choice_set(
    bgp: &Bgp<'_>,
    cs_id: ChoiceSetId,
    arena: &mut ChoiceArena,
    budget: &Arc<crate::budget::Budget>,
    stop: &dyn Fn() -> Result<()>,
    held: &mut crate::budget::Held,
) -> Result<Option<Option<ChoiceSetId>>> {
    let cs = arena.get(cs_id);
    let mut any_tautology = false;
    let mut needs_change = false;
    let mut kept = 0usize;
    for (idx, &a) in cs.atoms.iter().enumerate() {
        if idx.is_multiple_of(256) {
            stop()?;
        }
        if is_tautology(bgp, a) {
            any_tautology = true;
            needs_change = true;
            break;
        }
        if is_unrenderable(bgp, a) {
            needs_change = true;
        } else {
            kept += 1;
        }
    }
    if any_tautology {
        return Ok(Some(None));
    }
    if !needs_change {
        return Ok(Some(Some(cs_id)));
    }
    if kept == 0 {
        return Ok(None);
    }
    let tmp_held = crate::budget::Held::try_new(budget, kept.saturating_mul(size_of::<Atom>()))
        .map_err(|e| crate::query::memory_error(e, "the OWL 2 QL rewriting"))?;
    let mut filtered = Vec::with_capacity(kept);
    for (idx, &a) in cs.atoms.iter().enumerate() {
        if idx.is_multiple_of(256) {
            stop()?;
        }
        if !is_unrenderable(bgp, a) {
            filtered.push(a);
        }
    }
    let id = arena.intern_sorted(filtered, held, stop)?;
    drop(tmp_held);
    Ok(Some(Some(id)))
}

/// Apply substitution `sub` to a `ChoiceSetId`, returning:
/// - `Ok(None)` if unsatisfiable (`Top(Literal)` was the only atom),
/// - `Ok(Some(None))` if tautological (`Top(Free)`, `Top(NamedNode)`, or a reflexive role
///   whose unified endpoints collapse to a tautological `Top`),
/// - `Ok(Some(Some(new_id)))` otherwise.
fn apply_sub_to_choice_set(
    bgp: &Bgp<'_>,
    cs_id: ChoiceSetId,
    sub: &FxHashMap<u32, T>,
    arena: &mut ChoiceArena,
    budget: &Arc<crate::budget::Budget>,
    stop: &dyn Fn() -> Result<()>,
    held: &mut crate::budget::Held,
) -> Result<Option<Option<ChoiceSetId>>> {
    if sub.is_empty() {
        return Ok(Some(Some(cs_id)));
    }
    let cs = arena.get(cs_id);
    if !cs.vars.iter().any(|v| sub.contains_key(v)) {
        return Ok(Some(Some(cs_id)));
    }
    let tmp_held =
        crate::budget::Held::try_new(budget, cs.atoms.len().saturating_mul(size_of::<Atom>()))
            .map_err(|e| crate::query::memory_error(e, "the OWL 2 QL rewriting"))?;
    let mut mapped = Vec::with_capacity(cs.atoms.len());
    for (idx, &a) in cs.atoms.iter().enumerate() {
        if idx.is_multiple_of(256) {
            stop()?;
        }
        let m = a.map(|t| find(sub, t));
        if is_tautology(bgp, m) {
            return Ok(Some(None));
        }
        if let Atom::R(p, s, o) = m
            && bgp.tbox.reflexive.contains(&p)
            && (s == o || s == T::Free || o == T::Free)
        {
            let merged = if s == T::Free { o } else { s };
            if is_tautology(bgp, Atom::Top(merged)) {
                return Ok(Some(None));
            }
        }
        if matches!(m, Atom::Top(T::Const(c)) if !matches!(bgp.consts[c as usize], Term::NamedNode(_)))
        {
            continue;
        }
        mapped.push(m);
    }
    if mapped.is_empty() {
        return Ok(None);
    }
    mapped.sort_unstable();
    mapped.dedup();
    let id = arena.intern_sorted(mapped, held, stop)?;
    drop(tmp_held);
    Ok(Some(Some(id)))
}

/// Normalize an `FConj`'s slots (deduplicate, sort) and binds (deduplicate, sort).
fn normalize_fconj(mut slots: Vec<ChoiceSetId>, mut binds: Vec<(u32, T)>) -> FConj {
    slots.sort_unstable();
    slots.dedup();
    binds.sort_unstable();
    binds.dedup();
    FConj { slots, binds }
}

/// Head key for sorted intersection of unifiable atoms in two choice sets.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum UnifyHead {
    C(u32),
    R(u32),
}

fn unify_head(a: Atom) -> Option<UnifyHead> {
    match a {
        Atom::C(c, _) => Some(UnifyHead::C(c)),
        Atom::R(p, _, _) => Some(UnifyHead::R(p)),
        Atom::Top(_) | Atom::Rd(..) => None,
    }
}

/// Arena-backed coupled-component worklist with in-worklist subsumption compaction.
struct CoupledWorklist {
    conjs: Vec<(FConj, bool)>,
    superseded: Vec<bool>,
    seen: FxHashSet<FConj>,
    work_held: crate::budget::Held,
    conjs_vec_charged: usize,
    conjs_payload_charged: usize,
    superseded_charged: usize,
    seen_charged: usize,
    work_limit: usize,
    compactions: usize,
}

impl CoupledWorklist {
    const MAX_COMPACTIONS: usize = 8;

    fn new(budget: &Arc<crate::budget::Budget>, work_limit: usize) -> Self {
        Self {
            conjs: Vec::new(),
            superseded: Vec::new(),
            seen: FxHashSet::default(),
            work_held: crate::budget::Held::new(budget),
            conjs_vec_charged: 0,
            conjs_payload_charged: 0,
            superseded_charged: 0,
            seen_charged: 0,
            work_limit,
            compactions: 0,
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn enqueue(
        &mut self,
        conj: FConj,
        arena: &ChoiceArena,
        budget: &Arc<crate::budget::Budget>,
        stop: &dyn Fn() -> Result<()>,
        next: &mut usize,
        cur_conj: Option<&FConj>,
        cur_idx: &mut Option<usize>,
    ) -> Result<bool> {
        if self.seen.contains(&conj) {
            return Ok(true);
        }
        let b = conj.heap_bytes();
        self.work_held
            .try_grow(b.saturating_mul(2))
            .map_err(|e| crate::query::memory_error(e, "the OWL 2 QL rewriting"))?;
        self.conjs_payload_charged = self.conjs_payload_charged.saturating_add(b);
        admit_hashset_insert(
            &mut self.seen,
            conj.clone(),
            &mut self.work_held,
            &mut self.seen_charged,
        )?;
        admit_vec_push(
            &mut self.conjs,
            (conj, false),
            &mut self.work_held,
            &mut self.conjs_vec_charged,
        )?;
        admit_vec_push(
            &mut self.superseded,
            false,
            &mut self.work_held,
            &mut self.superseded_charged,
        )?;
        if self.conjs.len() <= self.work_limit {
            return Ok(true);
        }
        if self.compactions >= Self::MAX_COMPACTIONS {
            return Ok(false);
        }
        self.compactions += 1;
        let prev_len = self.conjs.len();
        let old_conjs = std::mem::take(&mut self.conjs);
        let old_superseded = std::mem::take(&mut self.superseded);
        let live: Vec<(FConj, bool)> = old_conjs
            .into_iter()
            .zip(old_superseded)
            .filter_map(|(entry, sup)| (!sup).then_some(entry))
            .collect();
        let pruned = prune::prune_subsumed(
            live,
            |(q, _)| q.slots.as_slice(),
            |(q, _)| q.binds.as_slice(),
            |(q, _), out| fill_bound_vars_fconj(q, arena, out),
            budget,
            stop,
        )?;
        let new_payload: usize = pruned
            .iter()
            .fold(0usize, |acc, (q, _)| acc.saturating_add(q.heap_bytes()));
        let new_vec = pruned.capacity().saturating_mul(size_of::<(FConj, bool)>());
        let new_sup = vec![false; pruned.len()];
        let new_sup_bytes = new_sup.capacity().saturating_mul(size_of::<bool>());
        let old_total = self
            .conjs_payload_charged
            .saturating_add(self.conjs_vec_charged)
            .saturating_add(self.superseded_charged);
        let new_total = new_payload
            .saturating_add(new_vec)
            .saturating_add(new_sup_bytes);
        if new_total > old_total {
            self.work_held
                .try_grow(new_total - old_total)
                .map_err(|e| crate::query::memory_error(e, "the OWL 2 QL rewriting"))?;
        } else {
            self.work_held.shrink(old_total - new_total);
        }
        self.conjs_payload_charged = new_payload;
        self.conjs_vec_charged = new_vec;
        self.superseded_charged = new_sup_bytes;
        self.conjs = pruned;
        self.superseded = new_sup;
        *next = 0;
        *cur_idx = cur_conj.and_then(|c| self.conjs.iter().position(|(q, _)| q == c));
        Ok(self.conjs.len() < prev_len && self.conjs.len() <= self.work_limit)
    }
}

/// Saturate one coupled component using an arena-backed, ID-based choice-set worklist.
/// Returns `Ok(None)` if the worklist exceeds `work_limit` (signaling residual cap overflow).
#[allow(clippy::too_many_arguments)]
fn saturate_coupled_component(
    bgp: &Bgp<'_>,
    comp: &[usize],
    init_closures: &[Vec<Atom>],
    arena: &mut ChoiceArena,
    memo: &mut OneAtomMemo<'_>,
    work_limit: usize,
    budget: &Arc<crate::budget::Budget>,
    stop: &dyn Fn() -> Result<()>,
    held: &mut crate::budget::Held,
) -> Result<Option<ComponentResult>> {
    // Build initial mask-homogeneous ChoiceSet options for each atom in `comp`.
    // Each option is `Option<ChoiceSetId>` (`None` = tautological empty slot).
    let mut per_atom_opts: Vec<Vec<Option<ChoiceSetId>>> = Vec::with_capacity(comp.len());
    for &atom_idx in comp {
        stop()?;
        let mut by_mask: BTreeMap<Vec<u32>, Vec<Atom>> = BTreeMap::new();
        let mut has_taut = false;
        for (idx, &a) in init_closures[atom_idx].iter().enumerate() {
            if idx.is_multiple_of(256) {
                stop()?;
            }
            if matches!(a, Atom::Top(T::Const(c)) if !matches!(bgp.consts[c as usize], Term::NamedNode(_)))
            {
                continue;
            }
            if is_tautology(bgp, a) {
                has_taut = true;
                continue;
            }
            by_mask.entry(atom_vars(a)).or_default().push(a);
        }
        let mut opts: Vec<Option<ChoiceSetId>> = Vec::with_capacity(by_mask.len() + 1);
        if has_taut {
            by_mask.remove(&Vec::new());
            opts.push(None);
        }
        for (_mask, mut atoms) in by_mask {
            atoms.sort_unstable();
            atoms.dedup();
            let id = arena.intern_sorted(atoms, held, stop)?;
            opts.push(Some(id));
        }
        if opts.is_empty() {
            // Unsatisfiable component.
            return Ok(Some(ComponentResult { conjs: Vec::new() }));
        }
        per_atom_opts.push(opts);
    }

    let mut wl = CoupledWorklist::new(budget, work_limit);
    let mut next = 0usize;
    let mut no_cur: Option<usize> = None;

    // Seed initial FConjs across per-atom mask choices inside this coupled component.
    let mut odo = vec![0usize; per_atom_opts.len()];
    loop {
        stop()?;
        let mut slots = Vec::with_capacity(per_atom_opts.len());
        for (k, &pos) in odo.iter().enumerate() {
            if let Some(id) = per_atom_opts[k][pos] {
                slots.push(id);
            }
        }
        let seed = normalize_fconj(slots, Vec::new());
        if !wl.enqueue(seed, arena, budget, stop, &mut next, None, &mut no_cur)? {
            return Ok(None);
        }
        let mut p = odo.len();
        while p > 0 {
            p -= 1;
            odo[p] += 1;
            if odo[p] < per_atom_opts[p].len() {
                break;
            }
            odo[p] = 0;
            if p == 0 {
                p = usize::MAX;
                break;
            }
        }
        if odo.is_empty() || p == usize::MAX {
            break;
        }
    }

    let mut expand_buf: Vec<Atom> = Vec::new();
    let mut expand_charged = 0usize;

    while next < wl.conjs.len() {
        if next.is_multiple_of(64) {
            stop()?;
        }
        let id = next;
        next += 1;
        if wl.conjs[id].1 || wl.superseded[id] {
            continue;
        }
        wl.conjs[id].1 = true;
        let conj = wl.conjs[id].0.clone();
        let mut cur_idx = Some(id);

        let mut steps = 0usize;
        let mut poll = || -> Result<()> {
            steps += 1;
            if steps.is_multiple_of(256) {
                stop()?;
            }
            Ok(())
        };

        // Count how many slots contain each variable `v`.
        let mut var_slot_count: FxHashMap<u32, u32> = FxHashMap::default();
        for &cs_id in &conj.slots {
            for &v in &arena.get(cs_id).vars {
                *var_slot_count.entry(v).or_default() += 1;
            }
        }

        // Step 0: `Atom::Top(T::Var(v))` elimination by `names_individual` in another slot,
        // and `unnamed_witness` for lone non-distinguished `Top(T::Var(v))`.
        for s_idx in 0..conj.slots.len() {
            let cs_id = conj.slots[s_idx];
            if !arena.get(cs_id).has_top {
                continue;
            }
            // Extract any `Top(Var(v))` variables in this slot.
            let top_vars: Vec<u32> = arena
                .get(cs_id)
                .atoms
                .iter()
                .filter_map(|a| match *a {
                    Atom::Top(T::Var(v)) => Some(v),
                    _ => None,
                })
                .collect();
            for v in top_vars {
                poll()?;
                let tv = T::Var(v);
                // (a) Check if another slot has atoms naming `v` as an individual.
                for j in 0..conj.slots.len() {
                    if j == s_idx {
                        continue;
                    }
                    let other_cs = arena.get(conj.slots[j]);
                    if other_cs.vars.binary_search(&v).is_err() {
                        continue;
                    }
                    let good_count = other_cs
                        .atoms
                        .iter()
                        .filter(|a| a.names_individual(tv, &bgp.tbox.objects))
                        .count();
                    if good_count == 0 {
                        continue;
                    }
                    let new_other = if good_count == other_cs.atoms.len() {
                        conj.slots[j]
                    } else {
                        let tmp_held = crate::budget::Held::try_new(
                            budget,
                            good_count.saturating_mul(size_of::<Atom>()),
                        )
                        .map_err(|e| crate::query::memory_error(e, "the OWL 2 QL rewriting"))?;
                        let good: Vec<Atom> = other_cs
                            .atoms
                            .iter()
                            .copied()
                            .filter(|a| a.names_individual(tv, &bgp.tbox.objects))
                            .collect();
                        let interned = arena.intern_sorted(good, held, stop)?;
                        drop(tmp_held);
                        interned
                    };
                    let mut new_slots = Vec::with_capacity(conj.slots.len() - 1);
                    for (k, &slot_id) in conj.slots.iter().enumerate() {
                        if k == s_idx {
                            continue;
                        }
                        if k == j {
                            new_slots.push(new_other);
                        } else {
                            new_slots.push(slot_id);
                        }
                    }
                    let f = normalize_fconj(new_slots, conj.binds.clone());
                    if !wl.enqueue(f, arena, budget, stop, &mut next, Some(&conj), &mut cur_idx)? {
                        return Ok(None);
                    }
                }
                // (b) `unnamed_witness`: `v` is non-distinguished, occurs in only this slot,
                // and is not referenced in `conj.binds`.
                if !bgp.vars[v as usize].1
                    && var_slot_count.get(&v).copied().unwrap_or(0) == 1
                    && !conj.binds.iter().any(|&(w, x)| w == v || x == tv)
                {
                    let mut new_slots = Vec::with_capacity(conj.slots.len() - 1);
                    for (k, &slot_id) in conj.slots.iter().enumerate() {
                        if k != s_idx {
                            new_slots.push(slot_id);
                        }
                    }
                    let f = normalize_fconj(new_slots, conj.binds.clone());
                    if !wl.enqueue(f, arena, budget, stop, &mut next, Some(&conj), &mut cur_idx)? {
                        return Ok(None);
                    }
                }
            }
        }

        // Step 1: One-atom saturation for each slot under current unbound variables.
        // Expands newly-unlocked existentials (after `reduce` drops a var count to 1)
        // without enumerating any untouched slot `j != s_idx`.
        let mut empty_taut_slots: Vec<usize> = Vec::new();
        for s_idx in 0..conj.slots.len() {
            let cs_id = conj.slots[s_idx];
            let step1_bytes = arena
                .get(cs_id)
                .atoms
                .len()
                .saturating_mul(size_of::<Atom>())
                .saturating_add(arena.get(cs_id).vars.len().saturating_mul(size_of::<u32>()));
            let step1_held = crate::budget::Held::try_new(budget, step1_bytes)
                .map_err(|e| crate::query::memory_error(e, "the OWL 2 QL rewriting"))?;
            let cs_atoms: Vec<Atom> = arena.get(cs_id).atoms.clone();
            let cs_vars: Vec<u32> = arena.get(cs_id).vars.clone();
            let mut by_mask: BTreeMap<Vec<u32>, Vec<Atom>> = BTreeMap::new();
            let mut has_taut = false;

            for &a in &cs_atoms {
                poll()?;
                let is_ub = |t: T| match t {
                    T::Free => true,
                    T::Var(v) => {
                        !bgp.vars[v as usize].1 && var_slot_count.get(&v).copied().unwrap_or(0) == 1
                    }
                    T::Const(_) => false,
                };
                let (s_unbound, o_unbound) = match a {
                    Atom::R(_, s, o) if s != o => (is_ub(s), is_ub(o)),
                    Atom::C(_, x) | Atom::Rd(_, x, _) => (is_ub(x), false),
                    _ => (false, false),
                };
                memo.expand_atom(
                    a,
                    s_unbound,
                    o_unbound,
                    bgp,
                    stop,
                    held,
                    &mut expand_buf,
                    &mut expand_charged,
                )?;
                for &derived in &expand_buf {
                    if matches!(derived, Atom::Top(T::Const(c)) if !matches!(bgp.consts[c as usize], Term::NamedNode(_)))
                    {
                        continue;
                    }
                    if is_tautology(bgp, derived) {
                        has_taut = true;
                        continue;
                    }
                    by_mask.entry(atom_vars(derived)).or_default().push(derived);
                }
            }

            if has_taut {
                by_mask.remove(&Vec::new());
                if cs_vars.is_empty() {
                    empty_taut_slots.push(s_idx);
                    if let Some(ci) = cur_idx {
                        wl.superseded[ci] = true;
                    }
                }
                let mut new_slots = Vec::with_capacity(conj.slots.len() - 1);
                for (k, &slot_id) in conj.slots.iter().enumerate() {
                    if k != s_idx {
                        new_slots.push(slot_id);
                    }
                }
                let f = normalize_fconj(new_slots, conj.binds.clone());
                if !wl.enqueue(f, arena, budget, stop, &mut next, Some(&conj), &mut cur_idx)? {
                    return Ok(None);
                }
            }

            for (mask, mut atoms) in by_mask {
                atoms.sort_unstable();
                atoms.dedup();
                if mask == cs_vars && atoms == cs_atoms {
                    continue;
                }
                if mask == cs_vars
                    && atoms.len() > cs_atoms.len()
                    && let Some(ci) = cur_idx
                {
                    wl.superseded[ci] = true;
                }
                let new_cs = arena.intern_sorted(atoms, held, stop)?;
                let mut new_slots = conj.slots.clone();
                new_slots[s_idx] = new_cs;
                let f = normalize_fconj(new_slots, conj.binds.clone());
                if !wl.enqueue(f, arena, budget, stop, &mut next, Some(&conj), &mut cur_idx)? {
                    return Ok(None);
                }
            }
            drop(cs_atoms);
            drop(cs_vars);
            drop(step1_held);
        }
        if empty_taut_slots.len() > 1 {
            let new_slots: Vec<ChoiceSetId> = conj
                .slots
                .iter()
                .enumerate()
                .filter_map(|(k, &slot_id)| (!empty_taut_slots.contains(&k)).then_some(slot_id))
                .collect();
            let f = normalize_fconj(new_slots, conj.binds.clone());
            if !wl.enqueue(f, arena, budget, stop, &mut next, Some(&conj), &mut cur_idx)? {
                return Ok(None);
            }
        }

        // Step 2: Coupled reflexive transitions (`R(p, s, o)` with `p` reflexive).
        if !bgp.tbox.reflexive.is_empty() {
            for s_idx in 0..conj.slots.len() {
                let cs_id = conj.slots[s_idx];
                let refl_count = arena
                    .get(cs_id)
                    .atoms
                    .iter()
                    .filter(|a| matches!(**a, Atom::R(p, ..) if bgp.tbox.reflexive.contains(&p)))
                    .count();
                if refl_count == 0 {
                    continue;
                }
                let refl_held = crate::budget::Held::try_new(
                    budget,
                    refl_count.saturating_mul(size_of::<(T, T)>()),
                )
                .map_err(|e| crate::query::memory_error(e, "the OWL 2 QL rewriting"))?;
                let refl_atoms: Vec<(T, T)> = arena
                    .get(cs_id)
                    .atoms
                    .iter()
                    .filter_map(|a| match *a {
                        Atom::R(p, s, o) if bgp.tbox.reflexive.contains(&p) => Some((s, o)),
                        _ => None,
                    })
                    .collect();
                for (s, o) in refl_atoms {
                    poll()?;
                    let Some((sub, raw_binds)) = bgp.unify_binds(&conj.binds, &[(s, o)]) else {
                        continue;
                    };
                    let (x, y) = (find(&sub, s), find(&sub, o));
                    let merged_t = if x == T::Free { y } else { x };
                    let top = Atom::Top(merged_t);
                    if matches!(top, Atom::Top(T::Const(c)) if !matches!(bgp.consts[c as usize], Term::NamedNode(_)))
                    {
                        continue;
                    }
                    let mut new_slots = Vec::with_capacity(conj.slots.len());
                    let top_var = match top {
                        Atom::Top(T::Var(v)) => Some(v),
                        _ => None,
                    };
                    if !is_tautology(bgp, top) {
                        new_slots.push(arena.intern_sorted(vec![top], held, stop)?);
                    }
                    let mut sat = true;
                    for (k, &other_id) in conj.slots.iter().enumerate() {
                        if k == s_idx {
                            continue;
                        }
                        match apply_sub_to_choice_set(
                            bgp, other_id, &sub, arena, budget, stop, held,
                        )? {
                            None => {
                                sat = false;
                                break;
                            }
                            Some(None) => {}
                            Some(Some(mapped_id)) => {
                                // If `top` already constrains `v` to be an individual and this
                                // slot only binds `v` while containing a reflexive `R(p, v, v)`
                                // (or `R(p, Free, v)` / `R(p, v, Free)`), it is strictly subsumed
                                // by `Top(v)` already in `new_slots`.
                                let subsumed_by_top = top_var.is_some_and(|v| {
                                    let cs = arena.get(mapped_id);
                                    cs.vars.as_slice() == [v]
                                        && cs.atoms.iter().any(|a| match *a {
                                            Atom::R(p, rs, ro)
                                                if bgp.tbox.reflexive.contains(&p)
                                                    && (rs == ro
                                                        || rs == T::Free
                                                        || ro == T::Free) =>
                                            {
                                                let m = if rs == T::Free { ro } else { rs };
                                                m == T::Var(v)
                                            }
                                            _ => false,
                                        })
                                });
                                if !subsumed_by_top {
                                    new_slots.push(mapped_id);
                                }
                            }
                        }
                    }
                    if !sat {
                        continue;
                    }
                    let new_binds = raw_binds
                        .into_iter()
                        .map(|(v, t)| (v, find(&sub, t)))
                        .collect();
                    let f = normalize_fconj(new_slots, new_binds);
                    if !wl.enqueue(f, arena, budget, stop, &mut next, Some(&conj), &mut cur_idx)? {
                        return Ok(None);
                    }
                }
                drop(refl_held);
            }
        }

        // Step 3: Coupled pairwise unification (`reduce`) between slots `i < j`.
        // Group unified atoms that share the exact same `(sub, new_binds, unified_mask)` into
        // one ChoiceSet so shared-hierarchy unifications stay factored and never cross-merge
        // across distinct substitutions or untouched slots.
        for i in 0..conj.slots.len() {
            for j in i + 1..conj.slots.len() {
                poll()?;
                if arena.get(conj.slots[i]).heads & arena.get(conj.slots[j]).heads == 0 {
                    continue;
                }
                let mut scratch_held = crate::budget::Held::new(budget);
                // The intersection only reads the arena. Borrow both sorted
                // slices and allocate reduction groups only for compatible heads.
                let atoms_i = &arena.get(conj.slots[i]).atoms;
                let atoms_j = &arena.get(conj.slots[j]).atoms;
                // Key: `(sorted_sub, sorted_binds, unified_vars)` -> unified atoms.
                type ReduceKey = (Vec<(u32, T)>, Vec<(u32, T)>, Vec<u32>);
                let mut grouped: BTreeMap<ReduceKey, Vec<Atom>> = BTreeMap::new();
                let mut grouped_vec_charged = 0usize;

                // Two-pointer head intersection over sorted `atoms_i` and `atoms_j`.
                let (mut pi, mut pj) = (0usize, 0usize);
                while pi < atoms_i.len() && pj < atoms_j.len() {
                    poll()?;
                    let Some(hi) = unify_head(atoms_i[pi]) else {
                        pi += 1;
                        continue;
                    };
                    let Some(hj) = unify_head(atoms_j[pj]) else {
                        pj += 1;
                        continue;
                    };
                    match hi.cmp(&hj) {
                        std::cmp::Ordering::Less => pi += 1,
                        std::cmp::Ordering::Greater => pj += 1,
                        std::cmp::Ordering::Equal => {
                            let mut ei = pi + 1;
                            while ei < atoms_i.len() && unify_head(atoms_i[ei]) == Some(hi) {
                                poll()?;
                                ei += 1;
                            }
                            let mut ej = pj + 1;
                            while ej < atoms_j.len() && unify_head(atoms_j[ej]) == Some(hj) {
                                poll()?;
                                ej += 1;
                            }
                            for &a in &atoms_i[pi..ei] {
                                for &b in &atoms_j[pj..ej] {
                                    poll()?;
                                    let (pairs_buf, pair_len) = match (a, b) {
                                        (Atom::C(_, s), Atom::C(_, t)) => {
                                            ([(s, t), (T::Free, T::Free)], 1)
                                        }
                                        (Atom::R(_, s1, o1), Atom::R(_, s2, o2)) => {
                                            ([(s1, s2), (o1, o2)], 2)
                                        }
                                        _ => continue,
                                    };
                                    let Some((sub, raw_binds)) =
                                        bgp.unify_binds(&conj.binds, &pairs_buf[..pair_len])
                                    else {
                                        continue;
                                    };
                                    let merge = |x: T, y: T| {
                                        let (x, y) = (find(&sub, x), find(&sub, y));
                                        if x == T::Free { y } else { x }
                                    };
                                    let unified = match (a, b) {
                                        (Atom::C(c, s), Atom::C(_, t)) => Atom::C(c, merge(s, t)),
                                        (Atom::R(p, s1, o1), Atom::R(_, s2, o2)) => {
                                            Atom::R(p, merge(s1, s2), merge(o1, o2))
                                        }
                                        _ => unreachable!(),
                                    };
                                    let mut canon_sub: Vec<(u32, T)> =
                                        sub.keys().map(|&k| (k, find(&sub, T::Var(k)))).collect();
                                    canon_sub.sort_unstable();
                                    let mut canon_binds: Vec<(u32, T)> = raw_binds
                                        .into_iter()
                                        .map(|(v, t)| (v, find(&sub, t)))
                                        .collect();
                                    canon_binds.sort_unstable();
                                    canon_binds.dedup();
                                    let u_vars = atom_vars(unified);
                                    let key = (canon_sub, canon_binds, u_vars);
                                    if let Some(list) = grouped.get_mut(&key) {
                                        admit_vec_push(
                                            list,
                                            unified,
                                            &mut scratch_held,
                                            &mut grouped_vec_charged,
                                        )?;
                                    } else {
                                        let key_bytes = key
                                            .0
                                            .len()
                                            .saturating_add(key.1.len())
                                            .saturating_mul(size_of::<(u32, T)>())
                                            .saturating_add(
                                                key.2.len().saturating_mul(size_of::<u32>()),
                                            )
                                            .saturating_add(size_of::<Atom>())
                                            .saturating_add(64);
                                        scratch_held.try_grow(key_bytes).map_err(|e| {
                                            crate::query::memory_error(e, "the OWL 2 QL rewriting")
                                        })?;
                                        grouped.insert(key, vec![unified]);
                                    }
                                }
                            }
                            pi = ei;
                            pj = ej;
                        }
                    }
                }

                for ((canon_sub, canon_binds, _u_vars), mut u_atoms) in grouped {
                    poll()?;
                    u_atoms.sort_unstable();
                    u_atoms.dedup();
                    let sub_bytes =
                        sparkles_budget::sizes::table_bytes_for::<(u32, T)>(canon_sub.len().max(4));
                    scratch_held
                        .try_grow(sub_bytes)
                        .map_err(|e| crate::query::memory_error(e, "the OWL 2 QL rewriting"))?;
                    let sub_map: FxHashMap<u32, T> = canon_sub.into_iter().collect();
                    let u_cs = arena.intern_sorted(u_atoms, held, stop)?;
                    let mut new_slots = Vec::with_capacity(conj.slots.len() - 1);
                    new_slots.push(u_cs);
                    let mut sat = true;
                    for (k, &other_id) in conj.slots.iter().enumerate() {
                        if k == i || k == j {
                            continue;
                        }
                        match apply_sub_to_choice_set(
                            bgp, other_id, &sub_map, arena, budget, stop, held,
                        )? {
                            None => {
                                sat = false;
                                break;
                            }
                            Some(None) => {}
                            Some(Some(mapped_id)) => new_slots.push(mapped_id),
                        }
                    }
                    drop(sub_map);
                    scratch_held.shrink(sub_bytes);
                    if !sat {
                        continue;
                    }
                    let f = normalize_fconj(new_slots, canon_binds);
                    if !wl.enqueue(f, arena, budget, stop, &mut next, Some(&conj), &mut cur_idx)? {
                        return Ok(None);
                    }
                }
                drop(scratch_held);
            }
        }
    }

    drop(expand_buf);
    held.shrink(expand_charged);
    drop(wl.seen);
    wl.work_held.shrink(wl.seen_charged);

    // Post-saturation cleanup: strip auxiliary roles and unsatisfiable `Top(Literal)`,
    // drop dead/superseded conjunctions, merge overlapping single-slot conjunctions in the
    // same `(binds, bound_vars)` bucket, and run indexed subsumption pruning.
    let mut cleanup_held = crate::budget::Held::new(budget);
    let mut cleaned: Vec<FConj> = Vec::new();
    let mut cleaned_charged = 0usize;
    let mut cleaned_seen: FxHashSet<FConj> = FxHashSet::default();
    let mut cleaned_seen_charged = 0usize;
    for (idx, (conj, _)) in wl.conjs.into_iter().enumerate() {
        stop()?;
        if wl.superseded.get(idx).copied().unwrap_or(false) {
            continue;
        }
        let mut slots = Vec::with_capacity(conj.slots.len());
        let mut alive = true;
        for &cs_id in &conj.slots {
            match clean_choice_set(bgp, cs_id, arena, budget, stop, held)? {
                None => {
                    alive = false;
                    break;
                }
                Some(None) => {}
                Some(Some(clean_id)) => slots.push(clean_id),
            }
        }
        if !alive {
            continue;
        }
        let fc = normalize_fconj(slots, conj.binds);
        if !cleaned_seen.contains(&fc) {
            let payload = 2 * fc.heap_bytes();
            cleanup_held
                .try_grow(payload)
                .map_err(|e| crate::query::memory_error(e, "the OWL 2 QL rewriting"))?;
            admit_hashset_insert(
                &mut cleaned_seen,
                fc.clone(),
                &mut cleanup_held,
                &mut cleaned_seen_charged,
            )?;
            admit_vec_push(&mut cleaned, fc, &mut cleanup_held, &mut cleaned_charged)?;
        }
    }
    drop(cleaned_seen);
    drop(wl.superseded);
    drop(wl.work_held);

    // Merge single-slot conjunctions sharing identical `(binds, bound_vars)` into one
    // ChoiceSet (exact distributive merge: `A ∨ B` with identical binds & mask).
    // Never merges multi-slot conjunctions (`(A ∧ B) ∨ (C ∧ D)` stays separate!).
    type SingleKey = (Vec<(u32, T)>, Vec<u32>);
    let mut single_buckets: BTreeMap<SingleKey, Vec<Atom>> = BTreeMap::new();
    let mut merged: Vec<FConj> = Vec::new();
    let mut merged_charged = 0usize;
    let mut bvars_tmp: Vec<u32> = Vec::new();
    let mut merge_steps = 0usize;
    for fc in cleaned {
        merge_steps += 1;
        if merge_steps.is_multiple_of(256) {
            stop()?;
        }
        if fc.slots.len() == 1 {
            fill_bound_vars_fconj(&fc, arena, &mut bvars_tmp);
            let src_atoms = &arena.get(fc.slots[0]).atoms;
            let add_bytes = src_atoms
                .len()
                .saturating_mul(size_of::<Atom>())
                .saturating_add(64);
            cleanup_held
                .try_grow(add_bytes)
                .map_err(|e| crate::query::memory_error(e, "the OWL 2 QL rewriting"))?;
            let entry = single_buckets
                .entry((fc.binds, bvars_tmp.clone()))
                .or_default();
            entry.extend_from_slice(src_atoms);
        } else {
            admit_vec_push(&mut merged, fc, &mut cleanup_held, &mut merged_charged)?;
        }
    }
    for ((binds, _mask), mut atoms) in single_buckets {
        merge_steps += 1;
        if merge_steps.is_multiple_of(256) {
            stop()?;
        }
        atoms.sort_unstable();
        atoms.dedup();
        let cs_id = arena.intern_sorted(atoms, held, stop)?;
        let fc = FConj {
            slots: vec![cs_id],
            binds,
        };
        admit_vec_push(&mut merged, fc, &mut cleanup_held, &mut merged_charged)?;
    }

    // Indexed subsumption pruning over `(binds, bound_vars)` buckets using Commit 1's trie.
    let pruned = prune::prune_subsumed(
        merged,
        |q| q.slots.as_slice(),
        |q| q.binds.as_slice(),
        |q, out| fill_bound_vars_fconj(q, arena, out),
        budget,
        stop,
    )?;
    drop(cleanup_held);

    Ok(Some(ComponentResult { conjs: pruned }))
}

/// Resolves symbol IDs to their IRI strings without dynamic dispatch.
#[derive(Clone, Copy)]
struct IriTable<'a> {
    tbox: &'a Tbox,
    base: u32,
    extra: &'a [NamedNode],
}

impl<'a> IriTable<'a> {
    fn get(self, s: u32) -> &'a str {
        if s >= self.base {
            self.extra[(s - self.base) as usize].as_str()
        } else {
            self.tbox.names[s as usize]
                .as_deref()
                .expect("a branch names no property of the normalization")
        }
    }
}

/// Partitioned shape alternatives for one [`ChoiceSet`] during in-place lowering.
struct ChoiceShapes {
    classes: BTreeMap<T, Vec<u32>>,
    roles_normal: BTreeMap<(T, T), Vec<u32>>,
    roles_pf: Vec<(u32, T, T)>,
    data_normal: BTreeMap<(T, u32), Vec<u32>>,
    data_pf: Vec<(u32, T, u32)>,
    tops: Vec<u32>,
}

impl ChoiceShapes {
    fn of(
        atoms: &[Atom],
        rw: &Rewriter<'_>,
        iri: IriTable<'_>,
        stop: &dyn Fn() -> Result<()>,
    ) -> Result<Self> {
        let mut classes: BTreeMap<T, Vec<u32>> = BTreeMap::new();
        let mut roles_normal: BTreeMap<(T, T), Vec<u32>> = BTreeMap::new();
        let mut roles_pf: Vec<(u32, T, T)> = Vec::new();
        let mut data_normal: BTreeMap<(T, u32), Vec<u32>> = BTreeMap::new();
        let mut data_pf: Vec<(u32, T, u32)> = Vec::new();
        let mut tops: Vec<u32> = Vec::new();

        for (idx, &a) in atoms.iter().enumerate() {
            if idx.is_multiple_of(256) {
                stop()?;
            }
            match a {
                Atom::C(c, x) => classes.entry(x).or_default().push(c),
                Atom::R(p, s, o) => {
                    if rw.is_property_function(iri.get(p)) {
                        roles_pf.push((p, s, o));
                    } else {
                        roles_normal.entry((s, o)).or_default().push(p);
                    }
                }
                Atom::Rd(p, x, d) => {
                    if rw.is_property_function(iri.get(p)) {
                        data_pf.push((p, x, d));
                    } else {
                        data_normal.entry((x, d)).or_default().push(p);
                    }
                }
                Atom::Top(T::Var(v)) => tops.push(v),
                Atom::Top(_) => {}
            }
        }
        Ok(Self {
            classes,
            roles_normal,
            roles_pf,
            data_normal,
            data_pf,
            tops,
        })
    }

    /// Number of rendered local `UNION` alternatives for this choice set.
    fn alt_count(&self) -> usize {
        self.classes.len()
            + self.roles_normal.len()
            + self.roles_pf.len()
            + self.data_normal.len()
            + self.data_pf.len()
            + self.tops.len()
    }

    /// Whether this choice set renders as a single plain or `VALUES` triple pattern
    /// (no local `UNION`, no `Rd` filter, no `Top` individuals).
    fn is_single_plain_or_values(&self) -> bool {
        self.alt_count() == 1
            && self.data_normal.is_empty()
            && self.data_pf.is_empty()
            && self.tops.is_empty()
    }

    /// Estimate the heap bytes of lowering this choice set over `graph_factor` input graphs.
    fn estimate_bytes(
        &self,
        consts: &[Term],
        names: &[Variable],
        iri: IriTable<'_>,
        graph_factor: usize,
        stop: &dyn Fn() -> Result<()>,
    ) -> Result<usize> {
        let term_len = |t: T| -> usize {
            match t {
                T::Const(c) => match &consts[c as usize] {
                    Term::NamedNode(n) => n.as_str().len(),
                    Term::Literal(l) => {
                        l.value().len()
                            + l.datatype().as_str().len()
                            + l.language().map_or(0, str::len)
                    }
                    _ => 64,
                },
                T::Free => FRESH_NAME_BYTES,
                T::Var(v) => names[v as usize].as_str().len(),
            }
        };
        let pattern_slot = size_of::<TriplePattern>().max(3 * 48);
        let value_slot = size_of::<Vec<Option<GroundTerm>>>()
            .saturating_add(size_of::<Option<GroundTerm>>().max(48));
        let value_table_overhead = size_of::<(Variable, Vec<NamedNode>)>()
            .saturating_add(FRESH_NAME_BYTES)
            .saturating_add(64);
        let rdf_type_len = oxrdf::vocab::rdf::TYPE.as_str().len();
        let mut total = 0usize;
        let mut steps = 0usize;
        let mut poll = || -> Result<()> {
            steps += 1;
            if steps.is_multiple_of(256) {
                stop()?;
            }
            Ok(())
        };

        for (&x, cs) in &self.classes {
            poll()?;
            let obj_len = if cs.len() > 1 {
                total = total.saturating_add(value_table_overhead);
                for &c in cs {
                    poll()?;
                    total = total.saturating_add(iri.get(c).len().saturating_add(value_slot));
                }
                FRESH_NAME_BYTES
            } else {
                iri.get(cs[0]).len()
            };
            let pat = term_len(x)
                .saturating_add(rdf_type_len)
                .saturating_add(obj_len)
                .saturating_add(pattern_slot)
                .saturating_mul(graph_factor);
            total = total.saturating_add(pat);
        }
        for (&(s, o), ps) in &self.roles_normal {
            poll()?;
            let pred_len = if ps.len() > 1 {
                total = total.saturating_add(value_table_overhead);
                for &p in ps {
                    poll()?;
                    total = total.saturating_add(iri.get(p).len().saturating_add(value_slot));
                }
                FRESH_NAME_BYTES
            } else {
                iri.get(ps[0]).len()
            };
            let pat = term_len(s)
                .saturating_add(pred_len)
                .saturating_add(term_len(o))
                .saturating_add(pattern_slot)
                .saturating_mul(graph_factor);
            total = total.saturating_add(pat);
        }
        for &(p, s, o) in &self.roles_pf {
            poll()?;
            let pat = term_len(s)
                .saturating_add(iri.get(p).len())
                .saturating_add(term_len(o))
                .saturating_add(pattern_slot);
            total = total.saturating_add(pat);
        }
        for (&(x, _d), ps) in &self.data_normal {
            poll()?;
            let pred_len = if ps.len() > 1 {
                total = total.saturating_add(value_table_overhead);
                for &p in ps {
                    poll()?;
                    total = total.saturating_add(iri.get(p).len().saturating_add(value_slot));
                }
                FRESH_NAME_BYTES
            } else {
                iri.get(ps[0]).len()
            };
            let pat = term_len(x)
                .saturating_add(pred_len)
                .saturating_add(FRESH_NAME_BYTES)
                .saturating_add(pattern_slot)
                .saturating_mul(graph_factor)
                .saturating_add(FILTER_BYTES);
            total = total.saturating_add(pat);
        }
        for &(p, x, _d) in &self.data_pf {
            poll()?;
            let pat = term_len(x)
                .saturating_add(iri.get(p).len())
                .saturating_add(FRESH_NAME_BYTES)
                .saturating_add(pattern_slot)
                .saturating_add(FILTER_BYTES);
            total = total.saturating_add(pat);
        }
        for &v in &self.tops {
            poll()?;
            total = total.saturating_add(
                names[v as usize]
                    .as_str()
                    .len()
                    .saturating_add(INDIVIDUALS_BYTES.saturating_mul(graph_factor)),
            );
        }
        // Account for balanced local `UNION` nodes when heterogeneous.
        let alts = self.alt_count();
        if alts > 1 {
            total = total.saturating_add((alts - 1).saturating_mul(2 * size_of::<GraphPattern>()));
        }
        Ok(total.saturating_add(64))
    }

    /// Estimate row count of this choice set from snapshot statistics (if available).
    fn estimate_rows(&self, rw: &Rewriter<'_>, iri: IriTable<'_>) -> Result<Option<f64>> {
        let Some(snap) = rw.snap else {
            return Ok(None);
        };
        if !self.tops.is_empty() {
            return Ok(None);
        }
        let mut steps = 0usize;
        let mut poll = || -> Result<()> {
            steps += 1;
            if steps.is_multiple_of(256) {
                (rw.stop)()?;
            }
            Ok(())
        };
        let ty = snap.lookup_iri(oxrdf::vocab::rdf::TYPE.as_str());
        let mut total = 0.0f64;
        for cs in self.classes.values() {
            for &c in cs {
                poll()?;
                let n = match (ty, snap.lookup_iri(iri.get(c))) {
                    (Some(t_id), Some(c_id)) => {
                        let Ok(cnt) = snap.count(Perm::Pos, &[t_id.0, c_id.0]) else {
                            return Ok(None);
                        };
                        cnt
                    }
                    _ => 0,
                };
                total += n as f64;
            }
        }
        let pred_count = |p: u32| -> Option<f64> {
            match snap.lookup_iri(iri.get(p)) {
                Some(p_id) => Some(snap.count(Perm::Pos, &[p_id.0]).ok()? as f64),
                None => Some(0.0),
            }
        };
        for ps in self.roles_normal.values() {
            for &p in ps {
                poll()?;
                let Some(cnt) = pred_count(p) else {
                    return Ok(None);
                };
                total += cnt;
            }
        }
        for &(p, _, _) in &self.roles_pf {
            poll()?;
            let Some(cnt) = pred_count(p) else {
                return Ok(None);
            };
            total += cnt;
        }
        for ps in self.data_normal.values() {
            for &p in ps {
                poll()?;
                let Some(cnt) = pred_count(p) else {
                    return Ok(None);
                };
                total += cnt;
            }
        }
        for &(p, _, _) in &self.data_pf {
            poll()?;
            let Some(cnt) = pred_count(p) else {
                return Ok(None);
            };
            total += cnt;
        }
        Ok(Some(total))
    }
}

fn values_gp(
    var: Variable,
    syms: &[u32],
    iri: IriTable<'_>,
    stop: &dyn Fn() -> Result<()>,
) -> Result<GraphPattern> {
    let mut bindings = Vec::with_capacity(syms.len());
    for (idx, &s) in syms.iter().enumerate() {
        if idx.is_multiple_of(256) {
            stop()?;
        }
        bindings.push(vec![Some(GroundTerm::NamedNode(NamedNode::new_unchecked(
            iri.get(s),
        )))]);
    }
    Ok(GraphPattern::Values {
        variables: vec![var],
        bindings,
    })
}

fn join_gp(acc: Option<GraphPattern>, next: GraphPattern) -> Option<GraphPattern> {
    Some(match acc {
        None => next,
        Some(left) => GraphPattern::Join {
            left: Box::new(left),
            right: Box::new(next),
        },
    })
}

/// Count `(alt_count, needs_pf_bgp_split)` for one `ChoiceSet` without allocating shape vectors.
fn count_slot_units(
    atoms: &[Atom],
    rw: &Rewriter<'_>,
    iri: IriTable<'_>,
    stop: &dyn Fn() -> Result<()>,
) -> Result<(usize, bool)> {
    let mut classes: FxHashSet<T> = FxHashSet::default();
    let mut roles_normal: FxHashSet<(T, T)> = FxHashSet::default();
    let mut data_normal: FxHashSet<(T, u32)> = FxHashSet::default();
    let mut roles_pf = 0usize;
    let mut data_pf = 0usize;
    let mut tops = 0usize;
    for (idx, &a) in atoms.iter().enumerate() {
        if idx.is_multiple_of(256) {
            stop()?;
        }
        match a {
            Atom::C(_, x) => {
                classes.insert(x);
            }
            Atom::R(p, s, o) => {
                if rw.is_property_function(iri.get(p)) {
                    roles_pf += 1;
                } else {
                    roles_normal.insert((s, o));
                }
            }
            Atom::Rd(p, x, d) => {
                if rw.is_property_function(iri.get(p)) {
                    data_pf += 1;
                } else {
                    data_normal.insert((x, d));
                }
            }
            Atom::Top(T::Var(_)) => {
                tops += 1;
            }
            Atom::Top(_) => {}
        }
    }
    let alts = classes.len() + roles_normal.len() + roles_pf + data_normal.len() + data_pf + tops;
    let needs_pf_bgp_split = alts > 1 && (roles_pf > 0 || data_pf > 0);
    Ok((alts, needs_pf_bgp_split))
}

/// Exact emitted branch units for an `FConj`: property-function splits multiply out across
/// branches, while non-PF heterogeneous local `UNION`s add within each emitted branch.
fn conj_units(pf_split_product: usize, non_pf_extra_alts: usize) -> usize {
    pf_split_product.saturating_mul(1usize.saturating_add(non_pf_extra_alts))
}

/// Count exact emitted branch units for one `FConj` without admitting or allocating algebra.
fn count_fconj_units(
    conj: &FConj,
    arena: &ChoiceArena,
    rw: &Rewriter<'_>,
    iri: IriTable<'_>,
) -> Result<usize> {
    let mut pf_split_product = 1usize;
    let mut non_pf_extra_alts = 0usize;
    for &cs_id in &conj.slots {
        let (alts, needs_pf_bgp_split) =
            count_slot_units(&arena.get(cs_id).atoms, rw, iri, rw.stop)?;
        if needs_pf_bgp_split {
            pf_split_product = pf_split_product.saturating_mul(alts);
        } else if alts > 1 {
            non_pf_extra_alts = non_pf_extra_alts.saturating_add(alts - 1);
        }
    }
    Ok(conj_units(pf_split_product, non_pf_extra_alts))
}

/// Lower one [`FConj`] in place: plain/VALUES single-shape slots share a compact BGP,
/// heterogeneous slots lower to balanced local `UNION`s with `VALUES` per identical shape,
/// `Rd` value-space filters stay inside their own alternative, property-function patterns
/// are placed on the right of the joins that bind their input variables, and `Assign`
/// wraps bindings.
fn lower_fconj(
    conj: &FConj,
    arena: &ChoiceArena,
    bgp: &Bgp<'_>,
    names: &[Variable],
    rw: &mut Rewriter<'_>,
    iri: IriTable<'_>,
    admit_held: &mut crate::budget::Held,
) -> Result<RenderedConj> {
    (rw.stop)()?;
    let graphs = rw.graphs;
    let graph_factor = 1 + graphs.len();
    let mut template_reads = 0usize;
    let mut has_pf_slots = false;

    // First pass: partition each slot into shapes and admit full lowered size BEFORE allocating.
    let mut slot_shapes: Vec<ChoiceShapes> = Vec::with_capacity(conj.slots.len());
    let mut est_bytes = 64usize;
    let mut est_rows: Option<f64> = Some(f64::INFINITY);
    let mut pf_split_product = 1usize;
    let mut non_pf_extra_alts = 0usize;

    for &cs_id in &conj.slots {
        let shapes = ChoiceShapes::of(&arena.get(cs_id).atoms, rw, iri, rw.stop)?;
        let alts = shapes.alt_count();
        let needs_pf_bgp_split =
            alts > 1 && (!shapes.roles_pf.is_empty() || !shapes.data_pf.is_empty());
        if needs_pf_bgp_split {
            pf_split_product = pf_split_product.saturating_mul(alts);
        } else if alts > 1 {
            non_pf_extra_alts = non_pf_extra_alts.saturating_add(alts - 1);
        }
        // VALUES shares one triple per shape. Property functions bypass
        // read_in, and individuals expands into three separate reads.
        let top_reads = shapes.tops.len().saturating_mul(3);
        let reads = shapes
            .classes
            .len()
            .saturating_add(shapes.roles_normal.len())
            .saturating_add(shapes.data_normal.len())
            .saturating_add(top_reads);
        est_bytes = est_bytes.saturating_add(rw.graph_bytes.saturating_mul(reads));
        if !shapes.is_single_plain_or_values() {
            if shapes.roles_pf.is_empty() && shapes.data_pf.is_empty() {
                template_reads = template_reads.saturating_add(reads);
            } else {
                has_pf_slots = true;
                template_reads = template_reads.saturating_add(top_reads);
            }
        }
        est_bytes = est_bytes.saturating_add(shapes.estimate_bytes(
            &bgp.consts,
            names,
            iri,
            graph_factor,
            rw.stop,
        )?);
        let slot_rows = shapes.estimate_rows(rw, iri)?;
        est_rows = match (est_rows, slot_rows) {
            (Some(cur), Some(r)) => Some(cur.min(r)),
            _ => None,
        };
        slot_shapes.push(shapes);
    }
    let units = conj_units(pf_split_product, non_pf_extra_alts);
    if pf_split_product > 1 {
        est_bytes = est_bytes
            .saturating_mul(pf_split_product)
            .saturating_add((pf_split_product - 1).saturating_mul(2 * size_of::<GraphPattern>()));
    }
    if conj.slots.is_empty() {
        est_rows = Some(1.0);
    }

    // Account for `Assign` bindings (including variable name lengths and literal languages).
    for &(v, t) in &conj.binds {
        if t == T::Free {
            continue;
        }
        let val_len = match t {
            T::Const(c) => match &bgp.consts[c as usize] {
                Term::NamedNode(n) => n.as_str().len(),
                Term::Literal(l) => {
                    l.value().len() + l.datatype().as_str().len() + l.language().map_or(0, str::len)
                }
                _ => 64,
            },
            T::Var(w) => names[w as usize].as_str().len(),
            T::Free => 0,
        };
        est_bytes = est_bytes
            .saturating_add(128)
            .saturating_add(val_len)
            .saturating_add(names[v as usize].as_str().len());
    }

    admit_held
        .try_grow(est_bytes)
        .map_err(|e| crate::query::memory_error(e, "the OWL 2 QL rewriting"))?;

    // PF products clone already expanded complex slots and individuals.
    // Their originals coexist with all branches until the product is built.
    let _templates = if has_pf_slots && template_reads > 0 && !graphs.is_empty() {
        Some(
            crate::budget::Held::try_new(&rw.budget, rw.graph_bytes.saturating_mul(template_reads))
                .map_err(|e| crate::query::memory_error(e, "the OWL 2 QL rewriting"))?,
        )
    } else {
        None
    };

    let tp = |t: T, rw: &mut Rewriter<'_>| -> TermPattern {
        match t {
            T::Const(c) => match &bgp.consts[c as usize] {
                Term::NamedNode(n) => TermPattern::NamedNode(n.clone()),
                Term::Literal(l) => TermPattern::Literal(l.clone()),
                other => unreachable!("a constant of a pattern: {other}"),
            },
            T::Free => TermPattern::Variable(rw.fresh_var()),
            T::Var(v) => TermPattern::Variable(names[v as usize].clone()),
        }
    };

    let mut plain_patterns: Vec<TriplePattern> = Vec::new();
    let mut plain_pf_patterns: Vec<TriplePattern> = Vec::new();
    let mut plain_values: Vec<(Variable, Vec<u32>)> = Vec::new();
    let mut complex_slots: Vec<GraphPattern> = Vec::new();
    // Property-function slots with multiple alternatives must keep each constant PF triple
    // on the right of the non-PF patterns and local unions that bind its input variables.
    enum BgpAlt {
        Plain(
            TriplePattern,
            Option<(Variable, Vec<u32>)>,
            Option<Expression>,
        ),
        Pf(TriplePattern, Option<Expression>),
        Complex(GraphPattern),
    }
    let mut pf_slots: Vec<Vec<BgpAlt>> = Vec::new();

    for shapes in slot_shapes {
        (rw.stop)()?;
        if shapes.is_single_plain_or_values() {
            if let Some((&x, cs)) = shapes.classes.iter().next() {
                let object = if cs.len() > 1 {
                    let sel = rw.fresh_var();
                    plain_values.push((sel.clone(), cs.clone()));
                    TermPattern::Variable(sel)
                } else {
                    TermPattern::NamedNode(NamedNode::new_unchecked(iri.get(cs[0])))
                };
                plain_patterns.push(TriplePattern {
                    subject: tp(x, rw),
                    predicate: NamedNodePattern::NamedNode(oxrdf::vocab::rdf::TYPE.into()),
                    object,
                });
            } else if let Some((&(s, o), ps)) = shapes.roles_normal.iter().next() {
                let predicate = if ps.len() > 1 {
                    let sel = rw.fresh_var();
                    plain_values.push((sel.clone(), ps.clone()));
                    NamedNodePattern::Variable(sel)
                } else {
                    NamedNodePattern::NamedNode(NamedNode::new_unchecked(iri.get(ps[0])))
                };
                plain_patterns.push(TriplePattern {
                    subject: tp(s, rw),
                    predicate,
                    object: tp(o, rw),
                });
            } else if let Some(&(p, s, o)) = shapes.roles_pf.first() {
                plain_pf_patterns.push(TriplePattern {
                    subject: tp(s, rw),
                    predicate: NamedNodePattern::NamedNode(NamedNode::new_unchecked(iri.get(p))),
                    object: tp(o, rw),
                });
            }
            continue;
        }

        let has_pf = !shapes.roles_pf.is_empty() || !shapes.data_pf.is_empty();
        if has_pf {
            let mut slot_alts: Vec<BgpAlt> = Vec::with_capacity(shapes.alt_count());
            for (x, cs) in shapes.classes {
                let (object, vals) = if cs.len() > 1 {
                    let sel = rw.fresh_var();
                    (TermPattern::Variable(sel.clone()), Some((sel, cs)))
                } else {
                    (
                        TermPattern::NamedNode(NamedNode::new_unchecked(iri.get(cs[0]))),
                        None,
                    )
                };
                slot_alts.push(BgpAlt::Plain(
                    TriplePattern {
                        subject: tp(x, rw),
                        predicate: NamedNodePattern::NamedNode(oxrdf::vocab::rdf::TYPE.into()),
                        object,
                    },
                    vals,
                    None,
                ));
            }
            for ((s, o), ps) in shapes.roles_normal {
                let (predicate, vals) = if ps.len() > 1 {
                    let sel = rw.fresh_var();
                    (NamedNodePattern::Variable(sel.clone()), Some((sel, ps)))
                } else {
                    (
                        NamedNodePattern::NamedNode(NamedNode::new_unchecked(iri.get(ps[0]))),
                        None,
                    )
                };
                slot_alts.push(BgpAlt::Plain(
                    TriplePattern {
                        subject: tp(s, rw),
                        predicate,
                        object: tp(o, rw),
                    },
                    vals,
                    None,
                ));
            }
            for (p, s, o) in shapes.roles_pf {
                slot_alts.push(BgpAlt::Pf(
                    TriplePattern {
                        subject: tp(s, rw),
                        predicate: NamedNodePattern::NamedNode(NamedNode::new_unchecked(
                            iri.get(p),
                        )),
                        object: tp(o, rw),
                    },
                    None,
                ));
            }
            for ((x, d), ps) in shapes.data_normal {
                let val_var = rw.fresh_var();
                let (predicate, vals) = if ps.len() > 1 {
                    let sel = rw.fresh_var();
                    (NamedNodePattern::Variable(sel.clone()), Some((sel, ps)))
                } else {
                    (
                        NamedNodePattern::NamedNode(NamedNode::new_unchecked(iri.get(ps[0]))),
                        None,
                    )
                };
                slot_alts.push(BgpAlt::Plain(
                    TriplePattern {
                        subject: tp(x, rw),
                        predicate,
                        object: TermPattern::Variable(val_var.clone()),
                    },
                    vals,
                    Some(datatype_filter(&val_var, iri.get(d))),
                ));
            }
            for (p, x, d) in shapes.data_pf {
                let val_var = rw.fresh_var();
                slot_alts.push(BgpAlt::Pf(
                    TriplePattern {
                        subject: tp(x, rw),
                        predicate: NamedNodePattern::NamedNode(NamedNode::new_unchecked(
                            iri.get(p),
                        )),
                        object: TermPattern::Variable(val_var.clone()),
                    },
                    Some(datatype_filter(&val_var, iri.get(d))),
                ));
            }
            for v in shapes.tops {
                let x = names[v as usize].clone();
                slot_alts.push(BgpAlt::Complex(individuals(&x, graphs, || rw.fresh_var())));
            }
            pf_slots.push(slot_alts);
            continue;
        }

        // Heterogeneous or filtered/Top slot: render each shape into its own alternative
        // and combine with a balanced local UNION.
        let mut alts: Vec<GraphPattern> = Vec::with_capacity(shapes.alt_count());

        for (x, cs) in shapes.classes {
            let (object, vals) = if cs.len() > 1 {
                let sel = rw.fresh_var();
                (TermPattern::Variable(sel.clone()), Some((sel, cs)))
            } else {
                (
                    TermPattern::NamedNode(NamedNode::new_unchecked(iri.get(cs[0]))),
                    None,
                )
            };
            let mut gp = read_in(
                vec![TriplePattern {
                    subject: tp(x, rw),
                    predicate: NamedNodePattern::NamedNode(oxrdf::vocab::rdf::TYPE.into()),
                    object,
                }],
                graphs,
            );
            if let Some((sel, syms)) = vals {
                gp = GraphPattern::Join {
                    left: Box::new(gp),
                    right: Box::new(values_gp(sel, &syms, iri, rw.stop)?),
                };
            }
            alts.push(gp);
        }

        for ((s, o), ps) in shapes.roles_normal {
            let (predicate, vals) = if ps.len() > 1 {
                let sel = rw.fresh_var();
                (NamedNodePattern::Variable(sel.clone()), Some((sel, ps)))
            } else {
                (
                    NamedNodePattern::NamedNode(NamedNode::new_unchecked(iri.get(ps[0]))),
                    None,
                )
            };
            let mut gp = read_in(
                vec![TriplePattern {
                    subject: tp(s, rw),
                    predicate,
                    object: tp(o, rw),
                }],
                graphs,
            );
            if let Some((sel, syms)) = vals {
                gp = GraphPattern::Join {
                    left: Box::new(gp),
                    right: Box::new(values_gp(sel, &syms, iri, rw.stop)?),
                };
            }
            alts.push(gp);
        }

        for ((x, d), ps) in shapes.data_normal {
            let val_var = rw.fresh_var();
            let (predicate, vals) = if ps.len() > 1 {
                let sel = rw.fresh_var();
                (NamedNodePattern::Variable(sel.clone()), Some((sel, ps)))
            } else {
                (
                    NamedNodePattern::NamedNode(NamedNode::new_unchecked(iri.get(ps[0]))),
                    None,
                )
            };
            let mut inner = read_in(
                vec![TriplePattern {
                    subject: tp(x, rw),
                    predicate,
                    object: TermPattern::Variable(val_var.clone()),
                }],
                graphs,
            );
            if let Some((sel, syms)) = vals {
                inner = GraphPattern::Join {
                    left: Box::new(inner),
                    right: Box::new(values_gp(sel, &syms, iri, rw.stop)?),
                };
            }
            // Value-space filter stays strictly inside its own Rd alternative.
            alts.push(GraphPattern::Filter {
                expr: datatype_filter(&val_var, iri.get(d)),
                inner: Box::new(inner),
            });
        }

        for v in shapes.tops {
            let x = names[v as usize].clone();
            alts.push(individuals(&x, graphs, || rw.fresh_var()));
        }

        if let Some(local) = balanced_union(alts) {
            complex_slots.push(local);
        }
    }

    let mut gp = if !pf_slots.is_empty() {
        let mut odo = vec![0usize; pf_slots.len()];
        let mut pf_branches: Vec<GraphPattern> = Vec::new();
        loop {
            (rw.stop)()?;
            let mut pats = plain_patterns.clone();
            let mut pf_pats = plain_pf_patterns.clone();
            let mut vals = plain_values.clone();
            let mut filters: Vec<Expression> = Vec::new();
            let mut extras: Vec<GraphPattern> = Vec::new();
            for (k, &pos) in odo.iter().enumerate() {
                match &pf_slots[k][pos] {
                    BgpAlt::Plain(t, v, f) => {
                        pats.push(t.clone());
                        if let Some((var, syms)) = v {
                            vals.push((var.clone(), syms.clone()));
                        }
                        if let Some(expr) = f {
                            filters.push(expr.clone());
                        }
                    }
                    BgpAlt::Pf(t, f) => {
                        pf_pats.push(t.clone());
                        if let Some(expr) = f {
                            filters.push(expr.clone());
                        }
                    }
                    BgpAlt::Complex(g) => extras.push(g.clone()),
                }
            }
            // Emit all non-PF patterns, VALUES tables, local UNIONs, and extras BEFORE
            // any property-function pattern so required PF inputs are already bound.
            let mut branch: Option<GraphPattern> = None;
            if !pats.is_empty() {
                branch = join_gp(branch, read_in(pats, graphs));
            }
            for (sel, syms) in vals {
                branch = join_gp(branch, values_gp(sel, &syms, iri, rw.stop)?);
            }
            for c in &complex_slots {
                branch = join_gp(branch, c.clone());
            }
            for e in extras {
                branch = join_gp(branch, e);
            }
            if !pf_pats.is_empty() {
                branch = join_gp(branch, GraphPattern::Bgp { patterns: pf_pats });
            }
            let mut branch = branch.unwrap_or_else(|| GraphPattern::Bgp {
                patterns: Vec::new(),
            });
            for f in filters {
                branch = GraphPattern::Filter {
                    expr: f,
                    inner: Box::new(branch),
                };
            }
            pf_branches.push(branch);
            let mut p = odo.len();
            while p > 0 {
                p -= 1;
                odo[p] += 1;
                if odo[p] < pf_slots[p].len() {
                    break;
                }
                odo[p] = 0;
                if p == 0 {
                    p = usize::MAX;
                    break;
                }
            }
            if p == usize::MAX {
                break;
            }
        }
        balanced_union(pf_branches).expect("non-empty pf branches")
    } else {
        // Emit non-PF plain patterns, VALUES, and heterogeneous local UNIONs BEFORE
        // singleton property-function patterns so PF inputs are bound by the left side.
        let mut base: Option<GraphPattern> = None;
        if !plain_patterns.is_empty() {
            base = join_gp(base, read_in(plain_patterns, graphs));
            for (sel, syms) in plain_values {
                base = join_gp(base, values_gp(sel, &syms, iri, rw.stop)?);
            }
        }
        for c in complex_slots {
            base = join_gp(base, c);
        }
        if !plain_pf_patterns.is_empty() {
            base = join_gp(
                base,
                GraphPattern::Bgp {
                    patterns: plain_pf_patterns,
                },
            );
        }
        base.unwrap_or_else(|| GraphPattern::Bgp {
            patterns: Vec::new(),
        })
    };

    // Preserve `Assign` (`LET`) semantics for correlated `EXISTS` / `LATERAL`.
    for &(v, t) in &conj.binds {
        let expression = match t {
            T::Const(c) => match &bgp.consts[c as usize] {
                Term::NamedNode(n) => Expression::NamedNode(n.clone()),
                Term::Literal(l) => Expression::Literal(l.clone()),
                other => unreachable!("a constant of a pattern: {other}"),
            },
            T::Var(w) => Expression::Variable(names[w as usize].clone()),
            T::Free => continue,
        };
        gp = GraphPattern::Assign {
            inner: Box::new(gp),
            variable: names[v as usize].clone(),
            expression,
        };
    }

    Ok(RenderedConj {
        pattern: gp,
        bytes: est_bytes,
        estimate: est_rows,
        units,
    })
}

/// A single closure serves both the small flat representation and the
/// factored lowering. Crossing maxUnion never restarts the hierarchy walk.
pub(super) struct Single<'a> {
    atoms: Vec<Atom>,
    coupled: bool,
    memo: OneAtomMemo<'a>,
    held: crate::budget::Held,
}

impl<'a> Single<'a> {
    pub(super) fn expand(bgp: &Bgp<'a>, q: &Cq, atom: Atom, rw: &Rewriter<'_>) -> Result<Self> {
        let unbound = bgp.unbound_terms(q);
        let (s, o) = match atom {
            Atom::R(_, s, o) => (unbound.contains(&s), unbound.contains(&o)),
            Atom::C(_, x) | Atom::Rd(_, x, _) => (unbound.contains(&x), false),
            Atom::Top(_) => (false, false),
        };
        let mut held = crate::budget::Held::new(&rw.budget);
        let mut memo = OneAtomMemo::new(bgp.tbox);
        let mut atoms = Vec::new();
        let coupled = memo.expand_atom(atom, s, o, bgp, rw.stop, &mut held, &mut atoms, &mut 0)?;
        Ok(Self {
            atoms,
            coupled,
            memo,
            held,
        })
    }

    pub(super) fn fits(&self, max: usize) -> bool {
        !self.coupled
            && self.atoms.len() <= max
            && !self.atoms.iter().any(|a| matches!(a, Atom::Top(_)))
    }

    pub(super) fn flat(
        self,
        bgp: &Bgp<'_>,
        rw: &Rewriter<'_>,
    ) -> Result<(Vec<Cq>, crate::budget::Held)> {
        let bytes = self
            .atoms
            .len()
            .checked_mul(size_of::<Cq>() + size_of::<Atom>() + 32)
            .ok_or_else(|| sparkles_core::Error::invalid("OWL 2 QL branch count overflow"))?;
        let held = crate::budget::Held::try_new(&rw.budget, bytes)
            .map_err(|e| crate::query::memory_error(e, "the OWL 2 QL rewriting"))?;
        let mut branches = Vec::with_capacity(self.atoms.len());
        for (i, atom) in self.atoms.into_iter().enumerate() {
            if i.is_multiple_of(256) {
                (rw.stop)()?;
            }
            if !is_unrenderable(bgp, atom) {
                branches.push(Cq {
                    atoms: vec![atom],
                    binds: Vec::new(),
                });
            }
        }
        Ok((branches, held))
    }
}

/// Rewrite a normalized BGP `q0` using factored choice-set saturation and in-place
/// lowering.
///
/// Returns `Ok(Outcome::Unchanged)` if no inclusion changed `q0`,
/// `Ok(Outcome::Derive(reason))` if residual irreducible alternatives or witness-suppression
/// copies exceed `rw.max_union` (without mutating `rw.emitted_held`), or
/// `Ok(Outcome::Rewritten(gp))` after transferring emitted credit to `rw.emitted_held`.
#[allow(clippy::too_many_arguments)]
pub(super) fn rewrite_bgp_factored(
    rw: &mut Rewriter<'_>,
    bgp: &Bgp<'_>,
    q0: Cq,
    base: u32,
    extra: &[NamedNode],
    pattern_count: usize,
    t0: std::time::Instant,
    single: Option<Single<'_>>,
) -> Result<Outcome> {
    (rw.stop)()?;
    let q0_norm = bgp.normalize(q0);
    let tbox = rw.tbox;

    let mut arena = ChoiceArena::new();
    let iri = IriTable { tbox, base, extra };
    let (partition, mut memo, mut work_held) = if let Some(single) = single {
        (
            FactorPartition {
                components: vec![vec![0]],
                init_closures: vec![single.atoms],
                has_coupled_reflexive: vec![single.coupled],
            },
            single.memo,
            single.held,
        )
    } else {
        let mut held = crate::budget::Held::new(&rw.budget);
        let mut memo = OneAtomMemo::new(tbox);
        let partition = partition_factors(bgp, &q0_norm, rw, iri, &mut memo, rw.stop, &mut held)?;
        (partition, memo, held)
    };

    // 2. Saturate each component independently (never cross-multiplying independent factors).
    let mut comp_results: Vec<ComponentResult> = Vec::with_capacity(partition.components.len());
    // Worklist ceiling inside coupled components allows exploring auxiliary/intermediate
    // conjunctions up to a bounded factor before pruning, while remaining linear in max_union.
    let work_limit = rw.max_union.saturating_mul(4).max(64);
    for comp in &partition.components {
        (rw.stop)()?;
        if comp.len() == 1 && !partition.has_coupled_reflexive[comp[0]] {
            let idx = comp[0];
            let res = saturate_independent_factor(
                bgp,
                idx,
                &partition.init_closures[idx],
                &mut arena,
                rw.stop,
                &mut work_held,
            )?;
            comp_results.push(res);
        } else {
            let Some(res) = saturate_coupled_component(
                bgp,
                comp,
                &partition.init_closures,
                &mut arena,
                &mut memo,
                work_limit,
                &rw.budget,
                rw.stop,
                &mut work_held,
            )?
            else {
                drop(comp_results);
                drop(partition);
                drop(arena);
                drop(memo);
                drop(work_held);
                return Ok(Outcome::Derive(format!(
                    "its rewriting passed budget.maxUnion ({} branches)",
                    rw.max_union
                )));
            };
            comp_results.push(res);
        }
    }
    drop(partition);
    drop(memo);

    // 3. Check `Unchanged`: every component has 1 surviving conjunction, no binds, and
    //    collectively the atoms are identically `q0_norm.atoms` with no expansion.
    let is_unchanged = comp_results.iter().all(|c| {
        c.conjs.len() == 1
            && c.conjs[0].binds.is_empty()
            && c.conjs[0]
                .slots
                .iter()
                .all(|&id| arena.get(id).atoms.len() == 1)
    }) && {
        let mut flat_atoms: Vec<Atom> = comp_results
            .iter()
            .flat_map(|c| c.conjs[0].slots.iter().map(|&id| arena.get(id).atoms[0]))
            .collect();
        flat_atoms.sort_unstable();
        flat_atoms == q0_norm.atoms
    };
    if is_unchanged {
        drop(comp_results);
        drop(arena);
        drop(work_held);
        return Ok(Outcome::Unchanged);
    }

    // If any component is unsatisfiable (zero surviving conjunctions), the whole BGP has no
    // answers, but in OWL 2 QL a BGP always keeps at least its original stored-fact branch
    // unless `Top(Literal)` made it empty; still handle cleanly with empty VALUES.
    if comp_results.iter().any(|c| c.conjs.is_empty()) {
        drop(comp_results);
        drop(arena);
        drop(work_held);
        return Ok(Outcome::Rewritten(GraphPattern::Values {
            variables: Vec::new(),
            bindings: Vec::new(),
        }));
    }

    // 4. Enforce `budget.maxUnion` (both emitted branch units, including exact property-function
    //    products, and witness-suppression copies) BEFORE reserving or allocating any emitted
    //    algebra, so cap overflows cleanly return `Outcome::Derive` even under tight memory.
    let mut comp_units: Vec<usize> = Vec::with_capacity(comp_results.len());
    // Keep the exact exclusion lists from the cap check. Lowering groups
    // masks in the same first-occurrence order, so no second index is needed.
    let mut exclusion_held = crate::budget::Held::new(&rw.budget);
    let mut exclusion_bytes = 0;
    let mut exclusions = Vec::new();
    let mut total_copies = 0usize;
    let mut bvars_buf: Vec<u32> = Vec::new();
    for comp in &comp_results {
        (rw.stop)()?;
        let mut comp_unit_sum = 0usize;
        let mut mask_units: Vec<(Vec<u32>, usize)> = Vec::new();
        for conj in &comp.conjs {
            let conj_units = count_fconj_units(conj, &arena, rw, iri)?;
            comp_unit_sum = comp_unit_sum.saturating_add(conj_units);
            let running_units = if comp_units.iter().all(|&u| u == 1) && comp_unit_sum <= 1 {
                1
            } else {
                comp_units
                    .iter()
                    .copied()
                    .fold(comp_unit_sum, usize::saturating_add)
            };
            if running_units > rw.max_union {
                drop(mask_units);
                drop(comp_results);
                drop(arena);
                drop(work_held);
                return Ok(Outcome::Derive(format!(
                    "its rewriting passed budget.maxUnion ({} branches)",
                    rw.max_union
                )));
            }
            fill_bound_vars_fconj(conj, &arena, &mut bvars_buf);
            if let Some((_, units)) = mask_units.iter_mut().find(|(s, _)| *s == bvars_buf) {
                *units = units.saturating_add(conj_units);
            } else {
                mask_units.push((bvars_buf.clone(), conj_units));
            }
        }
        comp_units.push(comp_unit_sum);

        let mut component = Vec::new();
        if mask_units.len() > 1 {
            let mask_idx = MaskIndex::build(
                mask_units.iter().map(|(s, _)| s.as_slice()).collect(),
                &rw.budget,
                rw.stop,
            )?;
            let capacity = mask_units
                .len()
                .checked_mul(size_of::<usize>())
                .ok_or_else(|| sparkles_core::Error::invalid("OWL 2 QL mask count overflow"))?;
            let _scratch = crate::budget::Held::try_new(&rw.budget, capacity)
                .map_err(|e| crate::query::memory_error(e, "the OWL 2 QL rewriting"))?;
            let mut wider_ids = Vec::with_capacity(mask_units.len());
            for (set, _) in &mask_units {
                (rw.stop)()?;
                mask_idx.strict_supersets(set, &mut wider_ids, rw.stop)?;
                let mut wider = Vec::new();
                for (i, &w_idx) in wider_ids.iter().enumerate() {
                    if i.is_multiple_of(256) {
                        (rw.stop)()?;
                    }
                    total_copies = total_copies.saturating_add(mask_units[w_idx].1);
                    if total_copies <= rw.max_union {
                        admit_vec_push(
                            &mut wider,
                            w_idx,
                            &mut exclusion_held,
                            &mut exclusion_bytes,
                        )?;
                    }
                }
                admit_vec_push(
                    &mut component,
                    wider,
                    &mut exclusion_held,
                    &mut exclusion_bytes,
                )?;
            }
            drop(mask_idx);
            if total_copies > rw.max_union {
                drop(mask_units);
                drop(comp_results);
                drop(arena);
                drop(work_held);
                return Ok(Outcome::Derive(format!(
                    "the rows it leaves to unnamed individuals need {total_copies} copies of its \
                     branches, past budget.maxUnion ({})",
                    rw.max_union
                )));
            }
        }
        admit_vec_push(
            &mut exclusions,
            component,
            &mut exclusion_held,
            &mut exclusion_bytes,
        )?;
    }

    // 5. Prepare shared variable names for BGP projection (including blank nodes) and lower
    //    each component in place, charging into a candidate `bgp_emitted` guard that transfers
    //    to `rw.emitted_held` ONLY after lowering succeeds.
    let names_bytes = bgp.vars.iter().fold(0usize, |bytes, (term, _)| {
        let len = match term {
            TermPattern::Variable(v) => v.as_str().len(),
            _ => FRESH_NAME_BYTES,
        };
        bytes.saturating_add(size_of::<Variable>().saturating_add(len))
    });
    let mut names_held = crate::budget::Held::try_new(&rw.budget, names_bytes)
        .map_err(|e| crate::query::memory_error(e, "the OWL 2 QL rewriting"))?;
    let mut names = Vec::with_capacity(bgp.vars.len());
    let mut visible_len = 0usize;
    let mut visible_bytes = 0usize;
    for (x, _) in &bgp.vars {
        names.push(match x {
            TermPattern::Variable(v) => {
                visible_len += 1;
                visible_bytes =
                    visible_bytes.saturating_add(size_of::<Variable>() + v.as_str().len());
                v.clone()
            }
            _ => rw.fresh_var(),
        });
    }

    let mut bgp_emitted = crate::budget::Held::new(&rw.budget);
    let mut groups_meta_held = crate::budget::Held::new(&rw.budget);
    let mut groups_meta_charged = 0usize;
    let mut comp_groups: Vec<Vec<(Vec<u32>, Vec<RenderedConj>)>> =
        Vec::with_capacity(comp_results.len());

    for (comp_idx, comp) in comp_results.iter().enumerate() {
        (rw.stop)()?;
        // Group surviving FConjs in this component by their sorted bound-variable mask.
        let mut groups: Vec<(Vec<u32>, Vec<RenderedConj>)> = Vec::new();
        let mut lowered_units = 0usize;

        for conj in &comp.conjs {
            let rendered = lower_fconj(conj, &arena, bgp, &names, rw, iri, &mut bgp_emitted)?;
            lowered_units = lowered_units.saturating_add(rendered.units);
            fill_bound_vars_fconj(conj, &arena, &mut bvars_buf);
            match groups.iter_mut().find(|(s, _)| *s == bvars_buf) {
                Some((_, g)) => {
                    admit_vec_push(g, rendered, &mut groups_meta_held, &mut groups_meta_charged)?;
                }
                None => {
                    let key_bytes = bvars_buf
                        .len()
                        .saturating_mul(size_of::<u32>())
                        .saturating_add(size_of::<RenderedConj>());
                    groups_meta_held
                        .try_grow(key_bytes)
                        .map_err(|e| crate::query::memory_error(e, "the OWL 2 QL rewriting"))?;
                    groups_meta_charged = groups_meta_charged.saturating_add(key_bytes);
                    admit_vec_push(
                        &mut groups,
                        (bvars_buf.clone(), vec![rendered]),
                        &mut groups_meta_held,
                        &mut groups_meta_charged,
                    )?;
                }
            }
        }
        debug_assert_eq!(lowered_units, comp_units[comp_idx]);
        comp_groups.push(groups);
    }

    // Done with arena & component metadata; release work buffers before building final tree.
    drop(comp_results);
    drop(arena);
    drop(work_held);

    let reported_branches = if comp_units.iter().all(|&u| u == 1) {
        1
    } else {
        comp_units
            .iter()
            .copied()
            .fold(0usize, usize::saturating_add)
    };

    // Process narrower masks first. Once the last possible user of a
    // group has taken its exclusion copy, move the original into the UNION.
    let mut comp_patterns: Vec<GraphPattern> = Vec::with_capacity(comp_groups.len());
    for (mut groups, component) in comp_groups.into_iter().zip(exclusions) {
        (rw.stop)()?;
        if groups.len() == 1 {
            let (_, group) = groups.into_iter().next().expect("one group");
            let pat = balanced_union(group.into_iter().map(|r| r.pattern).collect())
                .expect("group has a branch");
            comp_patterns.push(pat);
            continue;
        }

        let scratch_bytes = groups
            .len()
            .checked_mul(size_of::<usize>() + size_of::<Option<GraphPattern>>())
            .ok_or_else(|| sparkles_core::Error::invalid("OWL 2 QL group count overflow"))?;
        let _scratch = crate::budget::Held::try_new(&rw.budget, scratch_bytes)
            .map_err(|e| crate::query::memory_error(e, "the OWL 2 QL rewriting"))?;
        let mut order: Vec<_> = (0..groups.len()).collect();
        order.sort_unstable_by_key(|&i| groups[i].0.len());
        let mut parts: Vec<_> = (0..groups.len()).map(|_| None).collect();
        for i in order {
            (rw.stop)()?;
            let group = std::mem::take(&mut groups[i].1);
            let set = &groups[i].0;
            let own_est: Option<f64> = group.iter().map(|r| r.estimate).sum();
            let own = balanced_union(group.into_iter().map(|r| r.pattern).collect())
                .expect("group has a branch");
            let wider_ids = &component[i];
            if wider_ids.is_empty() {
                parts[i] = Some(own);
                continue;
            }
            let wider_est: Option<f64> = wider_ids
                .iter()
                .flat_map(|&w_idx| groups[w_idx].1.iter())
                .map(|r| r.estimate)
                .sum();
            let per_row = match super::fixed_witness_check() {
                Some(fixed) => fixed,
                None => match (own_est, wider_est) {
                    (Some(o), Some(w)) => o < super::PER_ROW_FRACTION * w,
                    _ => false,
                },
            };
            let mut wider_pats = Vec::new();
            let mut charged = 0;
            let mut scratch = crate::budget::Held::new(&rw.budget);
            for &idx in wider_ids {
                debug_assert!(groups[idx].0.len() > set.len() && !groups[idx].1.is_empty());
                for r in &groups[idx].1 {
                    (rw.stop)()?;
                    bgp_emitted
                        .try_grow(r.bytes)
                        .map_err(|e| crate::query::memory_error(e, "the OWL 2 QL rewriting"))?;
                    admit_vec_push(
                        &mut wider_pats,
                        r.pattern.clone(),
                        &mut scratch,
                        &mut charged,
                    )?;
                }
            }
            let w = balanced_union(wider_pats).expect("wider is non-empty");
            parts[i] = Some(if per_row {
                GraphPattern::Filter {
                    expr: Expression::Not(Box::new(Expression::Exists(Box::new(w)))),
                    inner: Box::new(own),
                }
            } else {
                GraphPattern::AntiJoin {
                    left: Box::new(own),
                    right: Box::new(GraphPattern::Distinct {
                        inner: Box::new(GraphPattern::Project {
                            inner: Box::new(w),
                            variables: set.iter().map(|&v| names[v as usize].clone()).collect(),
                        }),
                    }),
                }
            });
        }
        comp_patterns.push(
            balanced_union(parts.into_iter().flatten().collect()).expect("non-empty component"),
        );
    }
    drop(exclusion_held);
    drop(groups_meta_held);

    // 7. Join independent components at the BGP boundary, project to all original BGP
    //    bindings (including query bnodes), apply DISTINCT, then hide bnodes.
    let joined = comp_patterns
        .into_iter()
        .reduce(|l, r| GraphPattern::Join {
            left: Box::new(l),
            right: Box::new(r),
        })
        .expect("at least one component");

    bgp_emitted
        .try_merge(&mut names_held)
        .map_err(|e| crate::query::memory_error(e, "the OWL 2 QL rewriting"))?;
    drop(names_held);

    let mut gp = GraphPattern::Distinct {
        inner: Box::new(GraphPattern::Project {
            inner: Box::new(joined),
            variables: names,
        }),
    };
    if visible_len < bgp.vars.len() {
        bgp_emitted
            .try_grow(visible_bytes)
            .map_err(|e| crate::query::memory_error(e, "the OWL 2 QL rewriting"))?;
        let mut visible = Vec::with_capacity(visible_len);
        visible.extend(bgp.vars.iter().filter_map(|(term, _)| match term {
            TermPattern::Variable(v) => Some(v.clone()),
            _ => None,
        }));
        gp = GraphPattern::Project {
            inner: Box::new(gp),
            variables: visible,
        };
    }

    // Transfer candidate BGP reservation to `rw.emitted_held` only after successful lowering.
    rw.emitted_held
        .try_merge(&mut bgp_emitted)
        .map_err(|e| crate::query::memory_error(e, "the OWL 2 QL rewriting"))?;

    let mut counters = serde_json::Map::new();
    counters.insert("patterns".into(), pattern_count.into());
    counters.insert("branches".into(), reported_branches.into());
    rw.nodes.push(sparkles_core::sparql::exec::PlanInfo {
        operator: "Rewrite".into(),
        description: format!(
            "OWL 2 QL rewriting of {} pattern{} into {reported_branches} branch{}",
            pattern_count,
            if pattern_count == 1 { "" } else { "s" },
            if reported_branches == 1 { "" } else { "es" }
        ),
        time_ms: t0.elapsed().as_secs_f64() * 1000.0,
        actual_rows: -1,
        counters: Some(counters),
        ..Default::default()
    });
    Ok(Outcome::Rewritten(gp))
}
