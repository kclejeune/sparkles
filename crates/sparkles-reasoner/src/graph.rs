//! The facts the engine reads: an optional base tier (the input graphs, read from the
//! store's index permutations, see [`crate::facts`]) and the derived tier in memory
//! ([`crate::tier`]), with a hash index from triple to fact id over the derived tier.
//!
//! Facts are numbered from 0. The base tier is id 0 as a whole, whatever its size: an
//! access reads all of it or none, so its facts take no ids of their own. The derived facts
//! follow from `offset` on, which is [`BASE_IDS`] with a base tier and 0 without one, in
//! the order of their first derivation. Semi-naive evaluation restricts any access path to
//! an id range (`[lo, hi)`), and [`Graph::span`] counts the facts of one.
//!
//! The triple index is split into shards by a hash of the triple, so that a merge of new
//! facts deduplicates and fills them with one task per shard ([`Graph::merge`]). The merge
//! gives ids in the order of its input, whatever the number of threads.
//!
//! Incremental maintenance removes triples by marking their facts dead: a dead fact stays
//! in the tier's orders (evaluation skips it) but leaves the triple index, so the triple
//! can be added again as a new fact.
//!
//! The graph's heap is charged to the run's [`Budget`] by capacity
//! ([`Graph::heap_bytes`]). A buffer or table about to grow is charged its new
//! allocation first, with the old one, and the merge charges its working buffers before
//! it allocates them ([`crate::budget`]).

use crate::budget::{Budget, BudgetFailure, Held, Meter, table_bytes, table_capacity};
use crate::facts::{Base, Memo, Probe, ProbeFilter};
use crate::tier::{IndexError, IndexStopped, PreparedTierBatch, ROW, Tier, rows};
use hashbrown::HashTable;
use rayon::prelude::*;
use rustc_hash::{FxHashMap, FxHashSet};
use std::hash::BuildHasher;
use std::mem::size_of;
use std::sync::Arc;

pub(crate) use crate::tier::{Cands, Triple};

/// The ids before the first derived fact of a graph over a base tier.
pub(crate) const BASE_IDS: u32 = 1;

const SHARDS: usize = 64;
/// Batches smaller than this are merged on the calling thread.
const PAR_MIN: usize = 1 << 14;
/// Facts a merge found in the base tier that one shard of [`Graph::known`]'s cache
/// remembers. A full shard forgets them all, so the cache has a fixed size whatever
/// the input: a fact it forgot is emitted again and found in the base tier by the next
/// merge's probe.
pub(crate) const IN_BASE_SHARD: usize = 128;

/// Pre-admitted batch publication plan built by [`Graph::prepare_batch`] and published
/// infallibly by [`Graph::commit_batch`].
pub(crate) struct PreparedGraphPublish {
    grown_shards: Vec<(usize, HashTable<u32>)>,
    shard_is_grown: [bool; SHARDS],
    tier: PreparedTierBatch,
    commit_held: Held,
    scratch_held: Held,
}

#[inline]
fn hash3(t: &Triple) -> u64 {
    rustc_hash::FxBuildHasher.hash_one(t)
}

#[inline]
fn mix(x: u64) -> usize {
    // a multiplier other than the one of the maps' hasher, so that the bits that pick a
    // shard are not the bits a shard's map sorts by
    (x.wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 58) as usize
}

#[inline]
fn shard3(t: &Triple) -> usize {
    mix(t[0] ^ t[1].rotate_left(21) ^ t[2].rotate_left(42))
}

/// Physical nominal capacity of a `HashTable<u32>` derived from its live
/// `allocation_size()` (independent of tombstones reducing `tbl.capacity()`).
fn shard_phys_cap(tbl: &HashTable<u32>) -> usize {
    let alloc = tbl.allocation_size();
    if alloc == 0 {
        return 0;
    }
    let group = sparkles_budget::sizes::table_control_group_width();
    // For `u32` (size 4, align 4), `buckets >= 4` is a power of two so `4 * buckets`
    // is always a multiple of `max(4, group)` on 32-bit, arm64/64-bit, and x86_64/SSE2.
    let b = (alloc - group) / (size_of::<u32>() + 1);
    debug_assert_eq!(
        sparkles_budget::sizes::table_bytes_for_buckets_with_group(
            b,
            size_of::<u32>(),
            std::mem::align_of::<u32>(),
            group,
        ),
        alloc
    );
    if b < 8 { b - 1 } else { b / 8 * 7 }
}

/// Exact worst-case new allocation bytes for `tbl.reserve(add, ...)` when
/// `tbl.len() + add > tbl.capacity()`, matching hashbrown 0.16's `reserve_rehash_inner`:
/// - When `tbl.len() + add <= phys_cap / 2`, hashbrown rehashes in place (0 new bytes,
///   existing allocation stays live).
/// - Otherwise, hashbrown allocates a new table of capacity
///   `table_capacity((tbl.len() + add).max(phys_cap + 1))` while the old allocation is live.
fn shard_reserve_charge(tbl: &HashTable<u32>, add: usize) -> usize {
    let want = tbl.len().saturating_add(add);
    if want <= tbl.capacity() {
        return 0;
    }
    let phys_cap = shard_phys_cap(tbl);
    if phys_cap > 0 && want <= phys_cap / 2 {
        0
    } else {
        let target_cap = table_capacity(want.max(phys_cap.saturating_add(1)));
        sparkles_budget::sizes::table_bytes_for::<u32>(target_cap)
    }
}

fn shards<T: Default>() -> Vec<T> {
    (0..SHARDS).map(|_| T::default()).collect()
}

pub(crate) struct Graph {
    base: Option<Arc<Base>>,
    /// the derived facts, from `offset` on
    tier: Tier,
    /// the ids of the live derived triples, hashed by triple, by [`shard3`]
    index: Vec<HashTable<u32>>,
    /// facts a merge found in the base tier, by [`shard3`], so that evaluation does not
    /// emit them again: at most [`IN_BASE_SHARD`] per shard
    pub(crate) in_base: Vec<FxHashSet<Triple>>,
    live: usize,
    /// the first fact of a tail that [`merge_unindexed`](Self::merge_unindexed) appended
    /// to the columns and the triple index but not to the orders yet
    pending: Option<usize>,
    /// predicates of bookkeeping facts (the magic facts of a demand program) that atoms
    /// and `noValue` builtins with a variable predicate do not see
    hidden: Option<Arc<FxHashSet<u64>>>,
    /// whether the graph may hold the facts of declared relations (item 839), which
    /// [`set_relations`](Self::set_relations) says
    relations: bool,
    /// whether a predicate can be hidden: `hidden` is set or `relations` holds
    hides: bool,
    /// Union-Find equivalence classes for `owl:sameAs` canonical compression, when active
    equiv: Option<crate::equiv::EquivTable>,
    /// Compact union-find equivalence components for admitted symmetric+transitive
    /// OWL-RL object properties, when active.
    components: Option<crate::predicate_components::PredicateComponents>,
    /// the graph's heap, charged to the run's budget. Returned only after every owned
    /// graph payload above has been destroyed.
    held: Held,
    /// per-graph atomic list lookup instrumentation for tests (captures Rayon workers
    /// without cross-test interference)
    #[cfg(test)]
    pub(crate) list_probe: ListProbe,
}

impl Default for Graph {
    fn default() -> Graph {
        Graph {
            held: Held::new(&Budget::unlimited()),
            hidden: None,
            relations: false,
            hides: false,
            equiv: None,
            components: None,
            base: None,
            tier: Tier::new(0),
            index: shards(),
            in_base: shards(),
            live: 0,
            pending: None,
            #[cfg(test)]
            list_probe: ListProbe::default(),
        }
    }
}

/// The bound of the facts of declared relations that a run with `max_inferred` as its
/// limit of inferred triples may derive: four rows for each triple of the limit. Relation
/// facts are internal rows that no output holds, such as the cells and suffix paths of
/// property chains and the datatype tables of `owl-rl`, so the public limit counts only
/// triples, and the rows are charged to the memory budget as they arrive.
pub(crate) fn relation_row_bound(max_inferred: usize) -> usize {
    max_inferred.saturating_mul(4)
}

impl Graph {
    /// Hide the facts with these predicates from atoms and `noValue` builtins whose
    /// predicate is a variable.
    pub fn set_hidden(&mut self, preds: Arc<FxHashSet<u64>>) {
        self.hidden = (!preds.is_empty()).then_some(preds);
        self.hides = self.relations || self.hidden.is_some();
    }

    /// Attach or detach the Union-Find `owl:sameAs` equivalence table.
    pub(crate) fn set_equiv(&mut self, equiv: Option<crate::equiv::EquivTable>) {
        self.equiv = equiv;
    }

    #[inline]
    pub(crate) fn equiv(&self) -> Option<&crate::equiv::EquivTable> {
        self.equiv.as_ref()
    }

    #[inline]
    pub(crate) fn equiv_mut(&mut self) -> Option<&mut crate::equiv::EquivTable> {
        self.equiv.as_mut()
    }

    pub(crate) fn take_equiv(&mut self) -> Option<crate::equiv::EquivTable> {
        self.equiv.take()
    }

    /// Attach or detach compact symmetric+transitive predicate components.
    pub(crate) fn set_components(
        &mut self,
        components: Option<crate::predicate_components::PredicateComponents>,
    ) {
        self.components = components;
    }

    #[inline]
    pub(crate) fn components(&self) -> Option<&crate::predicate_components::PredicateComponents> {
        self.components.as_ref()
    }

    pub(crate) fn take_components(
        &mut self,
    ) -> Option<crate::predicate_components::PredicateComponents> {
        self.components.take()
    }

    #[inline]
    pub(crate) fn has_active_components(&self) -> bool {
        self.components
            .as_ref()
            .is_some_and(crate::predicate_components::PredicateComponents::has_active)
    }

    #[inline]
    pub(crate) fn has_equiv(&self) -> bool {
        self.equiv.is_some()
    }

    #[inline]
    pub(crate) fn equiv_plural(&self, x: u64) -> bool {
        self.equiv.as_ref().is_some_and(|e| e.is_plural(x))
    }

    #[inline]
    pub(crate) fn equiv_rep(&self, x: u64) -> u64 {
        self.equiv.as_ref().map_or(x, |e| e.rep(x))
    }

    #[inline]
    pub(crate) fn equiv_canonical(&self, t: Triple) -> Triple {
        self.equiv.as_ref().map_or(t, |e| e.canonical(t))
    }

    /// Whether a base-tier triple is visible to rule evaluation when `owl:sameAs`
    /// canonical compression is active: `owl:sameAs` triples are owned by the Union-Find
    /// table, and non-canonical base triples have their canonical image materialized in
    /// the base or derived tier.
    #[inline]
    pub(crate) fn base_triple_visible(&self, t: &Triple) -> bool {
        let Some(eq) = &self.equiv else {
            return true;
        };
        if t[1] == eq.same_as_id() {
            return false;
        }
        eq.is_empty() || (eq.is_rep(t[0]) && eq.is_rep(t[1]) && eq.is_rep(t[2]))
    }

    #[inline]
    pub(crate) fn tier(&self) -> &Tier {
        &self.tier
    }

    pub(crate) fn enable_records<'a>(
        &mut self,
        rules: impl Iterator<Item = &'a crate::engine::CRule> + Clone,
    ) -> Result<(), BudgetFailure> {
        self.tier.records = Some(crate::tier::records::Records::new(rules, &mut self.held)?);
        Ok(())
    }

    pub(crate) fn discard_records(&mut self) {
        if let Some(records) = self.tier.records.take() {
            self.held.shrink(records.bytes());
        }
    }

    pub(crate) fn record(&self, t: &Triple) -> Option<(&crate::tier::records::Schema, &[u64])> {
        let records = self.tier.records.as_ref()?;
        let row = self.position(t)?;
        records.get((row - self.offset()) as usize)
    }

    /// A retained instance is usable as evidence only while every premise
    /// is in the current closure. Propagate a failed base read to the caller.
    pub(crate) fn live_record(
        &self,
        t: &Triple,
    ) -> anyhow::Result<Option<(&crate::tier::records::Schema, &[u64])>> {
        let Some((schema, bindings)) = self.record(t) else {
            return Ok(None);
        };
        for premise in crate::tier::records::premises(schema, bindings) {
            if !self.try_contains(&premise)? {
                return Ok(None);
            }
        }
        Ok(Some((schema, bindings)))
    }

    pub(crate) fn record_instance(
        &mut self,
        row: u32,
        ri: usize,
        values: &[u64],
    ) -> Result<(), BudgetFailure> {
        let len = self.tier.count();
        let index = (row - self.offset()) as usize;
        if let Some(records) = &mut self.tier.records {
            records.resize(len, &mut self.held)?;
            records.put(index, ri, values, &mut self.held)?;
        }
        Ok(())
    }

    pub(crate) fn pack_records(&mut self) -> Result<(), BudgetFailure> {
        if let Some(mut records) = self.tier.records.take() {
            let offset = self.tier.offset();
            records.pack(|r| self.tier.alive(offset + r as u32), &mut self.held)?;
            self.tier.records = Some(records);
        }
        Ok(())
    }

    pub(crate) fn copy_records(&mut self, old: &Graph) -> Result<(), BudgetFailure> {
        if let Some(records) = &old.tier.records {
            let rows = (old.offset()..old.len())
                .filter(|&r| old.alive(r))
                .map(|r| (r - old.offset()) as usize);
            self.tier.records = Some(records.copy_rows(rows, self.live(), &mut self.held)?);
        }
        Ok(())
    }

    pub(crate) fn remap_records(&mut self, moved: &FxHashMap<u64, u64>) {
        if let Some(records) = &mut self.tier.records {
            records.remap(moved);
        }
    }

    pub(crate) fn move_record(&mut self, src: u32, dst: u32) -> Result<(), BudgetFailure> {
        let offset = self.offset();
        let len = self.tier.count();
        if let Some(records) = &mut self.tier.records {
            records.resize(len, &mut self.held)?;
            records.relocate((src - offset) as usize, (dst - offset) as usize);
        }
        Ok(())
    }

    pub(crate) fn forget_record(&mut self, row: u32) {
        let offset = self.offset();
        if let Some(records) = &mut self.tier.records {
            records.clear((row - offset) as usize);
        }
    }

    /// Live derived facts in id order (skipping dead rows).
    pub(crate) fn live_facts(&self) -> impl Iterator<Item = Triple> + '_ {
        let off = self.offset();
        (0..self.tier.count()).filter_map(move |i| {
            let id = off + i as u32;
            self.tier.alive(id).then(|| self.tier.triple(id))
        })
    }

    /// Re-canonicalize all base and live derived triples mentioning any term in `demoted`
    /// (terms that just ceased to be canonical representatives in `self.equiv`). Non-canonical
    /// derived rows are killed, and all canonicalized replacement triples are returned together
    /// with their budget charge so the caller can merge them as new delta facts.
    pub(crate) fn recanonicalize_demoted(
        &mut self,
        demoted: &[u64],
        list_ids: Option<[u64; 3]>,
        stopped: &dyn Fn() -> bool,
    ) -> anyhow::Result<(Vec<Triple>, Held)> {
        if stopped() {
            anyhow::bail!("reasoning cancelled");
        }
        let budget = self.held.budget().clone();
        let mut held = Held::new(&budget);
        if demoted.is_empty() || self.equiv.is_none() {
            return Ok((Vec::new(), held));
        }
        if self.live > 0 {
            self.ensure_index(true, true)?;
            self.ensure_index(false, true)?;
        }
        let same_as = self.equiv.as_ref().expect("checked").same_as_id();
        let mut rewritten: Vec<Triple> = Vec::new();
        let mut to_kill: Vec<Triple> = Vec::new();
        let mut kill_held = Held::new(&budget);
        let mut ticks = 0usize;
        let check_stop = |ticks: &mut usize| -> anyhow::Result<()> {
            *ticks += 1;
            if *ticks & 0x3FF == 0 && stopped() {
                anyhow::bail!("reasoning cancelled");
            }
            Ok(())
        };

        let push_triple =
            |v: &mut Vec<Triple>, h: &mut Held, t: Triple| -> Result<(), BudgetFailure> {
                if v.len() == v.capacity() {
                    let old = v.capacity();
                    let next = (old * 2).max(16);
                    h.try_grow(next * size_of::<Triple>())?;
                    v.reserve_exact(next - v.len());
                    h.shrink(old * size_of::<Triple>());
                }
                v.push(t);
                Ok(())
            };

        // Merging a list spine node (subject of rdf:first/rdf:rest, predicate itself, or
        // object of rdf:rest) alters RDF list structure and requires fallback. Merging only
        // the object of `rdf:first` (a list element such as an owl:AllDifferent or owl:oneOf
        // member) preserves the base list spine; `listMember` canonicalizes elements on read.
        let mutates_list_spine = |t: &Triple, d: u64| -> bool {
            let Some([first, rest, _]) = list_ids else {
                return false;
            };
            if t[1] == rest {
                return true;
            }
            if t[1] == first {
                return t[0] == d || t[1] == d;
            }
            false
        };

        for &d in demoted {
            check_stop(&mut ticks)?;
            // 1. Scan base tier for any triple mentioning `d` in s, p, or o.
            if let Some(base) = self.base.clone() {
                let eq = self.equiv.as_ref().expect("checked");
                let mut err: Option<anyhow::Error> = None;
                for pat in [
                    (Some(d), None, None),
                    (None, Some(d), None),
                    (None, None, Some(d)),
                ] {
                    if err.is_some() {
                        break;
                    }
                    base.for_each(pat.0, pat.1, pat.2, |t| {
                        ticks += 1;
                        if ticks & 0x3FF == 0 && stopped() {
                            err = Some(anyhow::anyhow!("reasoning cancelled"));
                            return false;
                        }
                        if t[1] == same_as {
                            return true;
                        }
                        if mutates_list_spine(&t, d) {
                            err = Some(
                                crate::equiv::RestartSameAs::new(
                                    "RDF list spine affected by owl:sameAs merge",
                                )
                                .into(),
                            );
                            return false;
                        }
                        let c = eq.canonical(t);
                        if let Err(e) = push_triple(&mut rewritten, &mut held, c) {
                            err = Some(e.into());
                            return false;
                        }
                        true
                    })?;
                }
                if let Some(e) = err {
                    return Err(e);
                }
            }
            // 2. Scan live derived tier for any triple mentioning `d` in s, p, or o.
            if self.live > 0 {
                let end = self.len();
                let eq = self.equiv.as_ref().expect("checked");
                for pat in [
                    (Some(d), None, None),
                    (None, Some(d), None),
                    (None, None, Some(d)),
                ] {
                    let cands = self.cands(pat.0, pat.1, pat.2, self.offset(), end);
                    for r in cands.iter() {
                        check_stop(&mut ticks)?;
                        if !self.alive(r) {
                            continue;
                        }
                        let t = self.triple(r);
                        if pat.0.is_some_and(|x| x != t[0])
                            || pat.1.is_some_and(|x| x != t[1])
                            || pat.2.is_some_and(|x| x != t[2])
                        {
                            continue;
                        }
                        if mutates_list_spine(&t, d) {
                            return Err(crate::equiv::RestartSameAs::new(
                                "derived RDF list spine affected by owl:sameAs merge",
                            )
                            .into());
                        }
                        push_triple(&mut to_kill, &mut kill_held, t)?;
                        if t[1] != same_as {
                            let c = eq.canonical(t);
                            push_triple(&mut rewritten, &mut held, c)?;
                        }
                    }
                }
            }
        }
        // Kill all non-canonical derived rows (duplicates in `to_kill` are harmless:
        // `self.kill` returns `Ok(false)` for an already-killed triple).
        for t in &to_kill {
            check_stop(&mut ticks)?;
            self.kill(t)?;
        }
        drop(to_kill);
        drop(kill_held);
        if stopped() {
            anyhow::bail!("reasoning cancelled");
        }
        Ok((rewritten, held))
    }

    /// Replace each live derived relation fact `(c0, key, h)` whose tail handle `h` is the
    /// old handle of a pair of `moved` with `(rep(c0), key, new)`, and return the
    /// replacements, charged, for the caller to merge as new delta facts (item 517). The
    /// pairs come from [`Terms::canonical_tails`](crate::terms::Terms::canonical_tails)
    /// after an `owl:sameAs` merge demoted a term that a tail holds, which
    /// [`recanonicalize_demoted`](Self::recanonicalize_demoted) does not read.
    pub(crate) fn recanonicalize_tails(
        &mut self,
        moved: &[(u64, u64)],
        stopped: &dyn Fn() -> bool,
    ) -> anyhow::Result<(Vec<Triple>, Held)> {
        let budget = self.held.budget().clone();
        let mut held = Held::new(&budget);
        if moved.is_empty() || self.equiv.is_none() || self.live == 0 {
            return Ok((Vec::new(), held));
        }
        self.ensure_index(true, true)?;
        self.ensure_index(false, true)?;
        let mut rewritten: Vec<Triple> = Vec::new();
        let mut to_kill: Vec<Triple> = Vec::new();
        let mut kill_held = Held::new(&budget);
        let end = self.len();
        for (i, &(old, new)) in moved.iter().enumerate() {
            if i & 0x3FF == 0 && stopped() {
                anyhow::bail!("reasoning cancelled");
            }
            let eq = self.equiv.as_ref().expect("checked");
            let cands = self.cands(None, None, Some(old), self.offset(), end);
            for r in cands.iter() {
                if !self.alive(r) {
                    continue;
                }
                let t = self.triple(r);
                if t[2] != old || !crate::ir::lower::is_key(t[1]) {
                    continue;
                }
                if to_kill.len() == to_kill.capacity() {
                    let next = (to_kill.capacity() * 2).max(16);
                    kill_held.try_grow((next - to_kill.capacity()) * size_of::<Triple>())?;
                    to_kill.reserve_exact(next - to_kill.len());
                }
                to_kill.push(t);
                if rewritten.len() == rewritten.capacity() {
                    let next = (rewritten.capacity() * 2).max(16);
                    held.try_grow((next - rewritten.capacity()) * size_of::<Triple>())?;
                    rewritten.reserve_exact(next - rewritten.len());
                }
                rewritten.push([eq.rep(t[0]), t[1], new]);
            }
        }
        for t in &to_kill {
            self.kill(t)?;
        }
        Ok((rewritten, held))
    }

    /// Say that the graph may hold the facts of declared relations, which every atom and
    /// `noValue` with a variable predicate must then skip. A run of a program with
    /// relations sets it before it adds a relation fact, and a graph without it pays one
    /// branch per fact of a variable predicate, as before relations existed.
    pub fn set_relations(&mut self) {
        self.relations = true;
        self.hides = true;
    }

    /// Whether [`set_relations`](Self::set_relations) said that the graph may hold the
    /// facts of declared relations.
    pub(crate) fn has_relations(&self) -> bool {
        self.relations
    }

    /// Whether `p` is one of the predicates [`set_hidden`](Self::set_hidden) names, such
    /// as a demand program's magic predicates, apart from the relation keys that
    /// [`is_hidden`](Self::is_hidden) also hides from atoms with a variable predicate.
    #[inline]
    pub(crate) fn hides_pred(&self, p: u64) -> bool {
        self.hides && self.hidden.as_ref().is_some_and(|h| h.contains(&p))
    }

    /// Whether facts with predicate `p` are hidden from a variable predicate: the facts
    /// of declared relations, whose predicate is a relation's key, when the graph may hold
    /// them, and the predicates of [`set_hidden`](Self::set_hidden).
    #[inline]
    pub fn is_hidden(&self, p: u64) -> bool {
        self.hides
            && (crate::ir::lower::is_key(p) || self.hidden.as_ref().is_some_and(|h| h.contains(&p)))
    }

    pub fn with_capacity(n: usize) -> Graph {
        let mut g = Graph::default();
        g.tier.reserve_exact(n);
        for m in &mut g.index {
            *m = HashTable::with_capacity(n / SHARDS);
        }
        g.settle().expect("unpooled graph construction");
        g
    }

    /// [`with_capacity`](Self::with_capacity), charged to `budget` before it allocates.
    pub fn try_with_capacity(n: usize, budget: &Arc<Budget>) -> Result<Graph, BudgetFailure> {
        let bytes = n
            .checked_mul(ROW)
            .and_then(|rows| {
                (SHARDS * table_bytes(table_capacity(n / SHARDS), 4)).checked_add(rows)
            })
            .and_then(|n| n.checked_add(Self::fixed_heap_bytes()))
            .ok_or_else(|| BudgetFailure::parent(sparkles_budget::ParentRefused::Overflow))?;
        let mut held = Held::try_new(budget, bytes)?;
        let mut g = Graph::with_capacity(n);
        // strict: the estimate above may fall short of the heap, and settling must not
        // pass the limit
        held.try_set(g.heap_bytes())?;
        g.held = held;
        Ok(g)
    }

    /// Charge the graph's heap to `budget` from now on, or fail when it does not fit.
    #[cfg(test)]
    pub fn set_budget(&mut self, budget: &Arc<Budget>) -> Result<(), BudgetFailure> {
        self.held = Held::try_new(budget, self.heap_bytes())?;
        Ok(())
    }

    /// Install already prepared credit; the caller retires the old owner after
    /// every component has committed and after leaving any enclosing lock.
    pub(crate) fn replace_credit(&mut self, held: Held) -> Held {
        assert_eq!(held.bytes(), self.heap_bytes());
        std::mem::replace(&mut self.held, held)
    }

    /// [`set_budget`](Self::set_budget), charging even past the limit.
    pub fn charge_to(&mut self, budget: &Arc<Budget>) -> Result<(), BudgetFailure> {
        let mut h = Held::new(budget);
        h.grow(self.heap_bytes())?;
        self.held = h;
        if let Some(eq) = &mut self.equiv {
            eq.charge_to(budget)?;
        }
        Ok(())
    }

    /// The budget the graph's heap is charged to.
    pub fn budget(&self) -> &Arc<Budget> {
        self.held.budget()
    }

    /// After the last rule probe, export reads the live row sequence and
    /// the base. Equality expansion also probes canonical triples by hash.
    /// Keep that index intact whenever equality is active.
    pub(crate) fn prepare_terminal_export(&mut self) -> Result<(), BudgetFailure> {
        self.tier.drop_probe_orders();
        for shard in &mut self.in_base {
            *shard = FxHashSet::default();
        }
        if self.equiv.as_ref().is_none_or(|eq| eq.is_empty()) {
            for shard in &mut self.index {
                *shard = HashTable::new();
            }
        }
        self.settle()
    }

    /// Bring the charge of the graph's heap in line with [`heap_bytes`](Self::heap_bytes),
    /// releasing what freed allocations held (and charging, past the limit if need be,
    /// what grew beyond the estimates).
    pub fn settle(&mut self) -> Result<(), BudgetFailure> {
        let n = self.heap_bytes();
        self.held.set(n)
    }

    /// [`settle`](Self::settle), failing instead of charging past the limit.
    pub fn try_settle(&mut self) -> Result<(), BudgetFailure> {
        let n = self.heap_bytes();
        self.held.try_set(n)
    }

    /// The heap of the derived tier, by the capacities of its buffers and tables: the
    /// tier's columns, orders and bitmaps, the triple index (by physical allocation size
    /// so tombstone churn and reuse never cause accounting drift) and the cache of base facts.
    pub fn heap_bytes(&self) -> usize {
        let mut n = self.tier.heap_bytes();
        n += self
            .index
            .iter()
            .map(HashTable::allocation_size)
            .sum::<usize>();
        n += self
            .in_base
            .iter()
            .map(|s| table_bytes(s.capacity(), size_of::<Triple>()))
            .sum::<usize>();
        n + Self::fixed_heap_bytes()
    }

    /// The heap of the shard vectors themselves.
    fn fixed_heap_bytes() -> usize {
        SHARDS * (size_of::<HashTable<u32>>() + size_of::<FxHashSet<Triple>>())
    }

    /// Unused step credit currently retained inside `self.held`.
    #[inline]
    pub(crate) fn held_credit(&self) -> usize {
        self.held.credit()
    }

    /// Strict lower bound on additional retained derived-tier heap bytes required to
    /// commit `missing` brand-new triples beyond already-charged spare row and
    /// triple-index shard capacity (ignoring temporary scratch released before commit).
    pub(crate) fn min_retained_growth_bytes(&self, missing: usize) -> usize {
        if missing == 0 {
            return 0;
        }
        let spare_rows = self.tier.capacity().saturating_sub(self.tier.count());
        let extra_rows = missing.saturating_sub(spare_rows);
        let row_bytes = extra_rows.saturating_mul(if self.tier.capacity() == 0 {
            rows::COMPACT_ROW
        } else {
            self.tier.row_width()
        });

        let spare_index: usize = self
            .index
            .iter()
            .map(|tbl| {
                shard_phys_cap(tbl)
                    .max(tbl.capacity())
                    .saturating_sub(tbl.len())
            })
            .sum();
        let extra_index = missing.saturating_sub(spare_index);
        let index_bytes = extra_index.saturating_mul(size_of::<u32>());

        row_bytes.saturating_add(index_bytes)
    }

    /// Make room for at least `want` more facts, in the columns and in each shard of
    /// the triple index, when there is less than `min` room. Growing them later copies the
    /// facts and rehashes the index while a run waits, so a closure kept for small runs
    /// gets this room once, after its commit. The growth is charged before it is
    /// allocated, and a charge past the limit fails.
    pub fn try_reserve_rows(&mut self, min: usize, want: usize) -> Result<(), BudgetFailure> {
        let (len, cap) = (self.tier.count(), self.tier.capacity());
        if cap - len < min {
            let new = len + want.max(min);
            let width = self.tier.row_width();
            self.held.try_grow(new * width)?;
            self.tier.reserve_exact(new - len);
            self.held.shrink(cap * width);
        }
        let (min, want) = (min.div_ceil(SHARDS), want.div_ceil(SHARDS));
        for s in 0..SHARDS {
            let t = &self.index[s];
            if t.capacity() - t.len() >= min {
                continue;
            }
            let old_bytes = t.allocation_size();
            let add = want.max(min);
            let charge = shard_reserve_charge(t, add);
            if charge > 0 {
                self.held.try_grow(charge)?;
            }
            let tier = &self.tier;
            self.index[s].reserve(add, |&r| hash3(&tier.triple(r)));
            let new_bytes = self.index[s].allocation_size();
            let held_after = old_bytes + charge;
            debug_assert!(
                held_after >= new_bytes,
                "shard reserve under-admitted: old={old_bytes} charge={charge} new={new_bytes}"
            );
            self.held.shrink(held_after - new_bytes);
        }
        self.try_settle()
    }

    /// A graph over `base`, whose derived facts start at [`BASE_IDS`].
    #[cfg(test)]
    pub fn with_base(base: Arc<Base>) -> Graph {
        Graph {
            tier: Tier::new(BASE_IDS),
            base: Some(base),
            ..Graph::default()
        }
    }

    /// [`with_base`](Self::with_base), charging the shard vectors to `budget` before
    /// constructing the graph.
    pub(crate) fn with_base_in(
        base: Arc<Base>,
        budget: &Arc<Budget>,
    ) -> Result<Graph, BudgetFailure> {
        let held = Held::try_new(budget, Self::fixed_heap_bytes())?;
        Ok(Graph {
            tier: Tier::new(BASE_IDS),
            base: Some(base),
            index: shards(),
            in_base: shards(),
            live: 0,
            pending: None,
            hidden: None,
            relations: false,
            hides: false,
            equiv: None,
            components: None,
            held,
            #[cfg(test)]
            list_probe: ListProbe::default(),
        })
    }

    /// [`with_base_in`](Self::with_base_in) with pre-admitted capacity for `n` derived facts.
    pub(crate) fn try_with_base_capacity(
        base: Arc<Base>,
        n: usize,
        budget: &Arc<Budget>,
    ) -> Result<Graph, BudgetFailure> {
        let mut g = Graph::try_with_capacity(n, budget)?;
        g.tier.set_offset(BASE_IDS);
        g.base = Some(base);
        Ok(g)
    }

    /// A graph over the same base tier and id numbers as this one, with room for `n`
    /// derived facts, charged to `budget` before it allocates when `strict` (and
    /// otherwise even past the limit).
    pub fn try_like(
        &self,
        n: usize,
        budget: &Arc<Budget>,
        strict: bool,
    ) -> Result<Graph, BudgetFailure> {
        let mut g = if strict || budget.parent().is_some() {
            Graph::try_with_capacity(n, budget)?
        } else {
            let mut g = Graph::with_capacity(n);
            g.charge_to(budget)?;
            g
        };
        g.tier.set_offset(self.offset());
        g.base = self.base.clone();
        // a rebuild, such as a compaction's, copies relation rows with the live rows
        if self.relations {
            g.set_relations();
        }
        Ok(g)
    }

    /// Replace the base tier by `base`, the input graphs of a later snapshot of the same
    /// generation. The derived facts keep their ids, since the base tier is read as a whole
    /// through the ids before [`offset`](Self::offset), whatever its size. The cache of base facts that merges found is emptied, since
    /// the new tier may not hold them.
    pub fn set_base(&mut self, base: Arc<Base>) -> Result<(), BudgetFailure> {
        debug_assert!(self.base.is_some() && self.offset() > 0);
        debug_assert!(
            self.base
                .as_ref()
                .is_some_and(|old| Arc::ptr_eq(&old.snap.generation, &base.snap.generation)),
            "a base tier of another generation"
        );
        self.base = Some(base);
        for k in &mut self.in_base {
            *k = FxHashSet::default();
        }
        self.settle()
    }

    /// [`set_base`](Self::set_base), returning the tier it replaced.
    pub fn swap_base(&mut self, base: Arc<Base>) -> Result<Option<Arc<Base>>, BudgetFailure> {
        let old = self.base.clone();
        self.set_base(base)?;
        Ok(old)
    }

    /// The base tier, to change, while no one else shares it.
    pub fn base_mut(&mut self) -> Option<&mut Base> {
        self.base.as_mut().and_then(Arc::get_mut)
    }

    /// Whether the base tier cannot be mutated exclusively.
    pub(crate) fn base_is_shared(&self) -> bool {
        self.base
            .as_ref()
            .is_some_and(|b| Arc::strong_count(b) > 1 || Arc::weak_count(b) > 0)
    }

    /// The base tier, if the graph has one.
    #[inline]
    pub fn base(&self) -> Option<&Base> {
        self.base.as_deref()
    }

    /// The base tier, shared.
    pub fn base_arc(&self) -> Option<Arc<Base>> {
        self.base.clone()
    }

    /// The first derived id: the ids before it are the base tier.
    #[inline]
    pub fn offset(&self) -> u32 {
        self.tier.offset()
    }

    #[inline]
    pub fn len(&self) -> u32 {
        self.tier.len()
    }

    /// The derived facts, dead ones included.
    #[inline]
    pub fn derived_len(&self) -> usize {
        self.tier.count()
    }

    /// The derived facts in id order, dead ones included.
    #[inline]
    pub fn facts(&self) -> impl Iterator<Item = Triple> + '_ {
        self.tier.facts()
    }

    /// The derived facts from the `from`-th on, in id order.
    pub fn facts_from(&self, from: usize) -> impl Iterator<Item = Triple> + '_ {
        self.tier.facts_range(from, self.tier.count())
    }

    /// The `lo`-th to the `hi`-th derived facts, in id order.
    pub fn facts_range(&self, lo: usize, hi: usize) -> impl Iterator<Item = Triple> + '_ {
        self.tier.facts_range(lo, hi)
    }

    /// The triple of a derived fact.
    #[inline]
    pub fn triple(&self, id: u32) -> Triple {
        self.tier.triple(id)
    }

    /// Add a triple; returns false if it was already present.
    #[cfg(test)]
    pub fn add(&mut self, t: Triple) -> bool {
        self.add_batch(std::iter::once(t)) == 1
    }

    /// Add triples (duplicates are skipped) on the calling thread; returns the number of
    /// new triples. The base tier is not consulted: the caller adds facts that are not in
    /// it.
    #[cfg(any(test, feature = "bench-internals"))]
    pub fn add_batch(&mut self, ts: impl IntoIterator<Item = Triple>) -> usize {
        let n = self.add_rows(ts, false, true, true);
        n.expect("charges that may pass the limit do not fail")
    }

    /// [`try_add_batch`](Self::try_add_batch), which without `strict` charges past the
    /// limit and fails only when the row ids run out.
    pub fn add_batch_with(
        &mut self,
        ts: impl IntoIterator<Item = Triple>,
        strict: bool,
    ) -> Result<usize, BudgetFailure> {
        self.add_rows(ts, strict, true, true)
    }

    /// [`add_batch`](Self::add_batch), failing when a buffer or table that has to grow
    /// does not fit the budget. The graph is unusable after an error.
    pub fn try_add_batch(
        &mut self,
        ts: impl IntoIterator<Item = Triple>,
    ) -> Result<usize, BudgetFailure> {
        self.add_rows(ts, true, true, true)
    }

    /// Prepare all allocations, triple-index shard replacements, order compactions,
    /// sorted runs, and bitmap capacity growths needed to append a single-predicate batch
    /// of distinct, non-live `triples` and subsequently kill rows up to `max_kill` and
    /// flag rows up to `max_flag_existing` (plus appended rows) — without mutating `self`.
    ///
    /// On error (budget refusal or cancellation), `self` is completely untouched and all
    /// temporary reservations are released. On success, pass the returned handle to
    /// [`commit_batch`](Self::commit_batch) to publish atomically without releasing
    /// pre-admitted credit back to a parent budget first.
    pub(crate) fn prepare_batch(
        &self,
        triples: &[Triple],
        max_kill: Option<u32>,
        max_flag_existing: Option<u32>,
        ctx: &str,
        check: &mut dyn FnMut() -> anyhow::Result<()>,
    ) -> anyhow::Result<PreparedGraphPublish> {
        debug_assert!(
            self.pending.is_none(),
            "prepare_batch over an unindexed tail"
        );
        check()?;
        self.tier
            .admit_ids(triples.len())
            .map_err(|e| e.with_context(ctx.into()))?;
        let budget = self.held.budget();
        let mut commit_held = Held::new(budget);
        let mut scratch_held = Held::new(budget);

        let first = self.len();
        let max_flag = if !triples.is_empty() {
            let future_max = first
                .saturating_add(u32::try_from(triples.len()).unwrap_or(u32::MAX))
                .saturating_sub(1);
            Some(max_flag_existing.map_or(future_max, |m| m.max(future_max)))
        } else {
            max_flag_existing
        };

        let mut shard_adds = [0usize; SHARDS];
        for (idx, t) in triples.iter().enumerate() {
            if idx & 0x3FF == 0 {
                check()?;
            }
            debug_assert!(
                self.position(t).is_none(),
                "prepare_batch expects non-live triples"
            );
            shard_adds[shard3(t)] += 1;
        }

        let mut grown_count = 0usize;
        for (s, &add) in shard_adds.iter().enumerate() {
            if add > 0 && self.index[s].len() + add > self.index[s].capacity() {
                grown_count += 1;
            }
        }
        let grown_vec_bytes = grown_count * size_of::<(usize, HashTable<u32>)>();
        if grown_vec_bytes > 0 {
            scratch_held
                .try_grow(grown_vec_bytes)
                .map_err(|e| e.with_context(ctx.into()))?;
        }
        let mut grown_shards = Vec::with_capacity(grown_count);
        let mut shard_is_grown = [false; SHARDS];
        let mut shard_slot = [usize::MAX; SHARDS];
        for (s, &add) in shard_adds.iter().enumerate() {
            if add == 0 {
                continue;
            }
            let tbl = &self.index[s];
            if tbl.len() + add > tbl.capacity() {
                check()?;
                let want = tbl.len() + add;
                let cap_est = table_capacity(want);
                let tbl_bytes = sparkles_budget::sizes::table_bytes_for::<u32>(cap_est);
                commit_held
                    .try_grow(tbl_bytes)
                    .map_err(|e| e.with_context(ctx.into()))?;
                let mut next = HashTable::with_capacity(want);
                let actual_bytes = next.allocation_size();
                if actual_bytes > tbl_bytes {
                    commit_held
                        .try_grow(actual_bytes - tbl_bytes)
                        .map_err(|e| e.with_context(ctx.into()))?;
                } else if actual_bytes < tbl_bytes {
                    commit_held.shrink(tbl_bytes - actual_bytes);
                }
                for (copy_idx, &r) in tbl.iter().enumerate() {
                    if copy_idx & 0x3FF == 0 {
                        check()?;
                    }
                    let h = hash3(&self.tier.triple(r));
                    next.insert_unique(h, r, |&id| hash3(&self.tier.triple(id)));
                }
                shard_is_grown[s] = true;
                shard_slot[s] = grown_shards.len();
                grown_shards.push((s, next));
            }
        }
        for (j, t) in triples.iter().enumerate() {
            if j & 0x3FF == 0 {
                check()?;
            }
            let s = shard3(t);
            if shard_is_grown[s] {
                let id = first + j as u32;
                let h = hash3(t);
                let next = &mut grown_shards[shard_slot[s]].1;
                next.insert_unique(h, id, |&r| {
                    if r < first {
                        hash3(&self.tier.triple(r))
                    } else {
                        hash3(&triples[(r - first) as usize])
                    }
                });
            }
        }

        let tier = self.tier.prepare_single_predicate_batch(
            triples,
            max_kill,
            max_flag,
            &mut commit_held,
            &mut scratch_held,
            ctx,
            check,
        )?;

        Ok(PreparedGraphPublish {
            grown_shards,
            shard_is_grown,
            tier,
            commit_held,
            scratch_held,
        })
    }

    /// Infallibly publish a [`PreparedGraphPublish`] created by [`prepare_batch`](Self::prepare_batch).
    /// Absorbs all pre-admitted credit directly into `self.held` without releasing back to
    /// the parent budget first, then settles downward to the exact post-commit heap.
    pub(crate) fn commit_batch(&mut self, triples: &[Triple], batch: PreparedGraphPublish) {
        let PreparedGraphPublish {
            grown_shards,
            shard_is_grown,
            tier,
            commit_held,
            scratch_held,
        } = batch;
        self.held.absorb(commit_held);
        let first = self.len();
        self.tier.commit_single_predicate_batch(triples, tier);
        for (s, next) in grown_shards {
            let old = std::mem::replace(&mut self.index[s], next);
            drop(old);
        }
        for (j, t) in triples.iter().enumerate() {
            let s = shard3(t);
            if !shard_is_grown[s] {
                let id = first + j as u32;
                let h = hash3(t);
                let tier = &self.tier;
                self.index[s].insert_unique(h, id, |&r| hash3(&tier.triple(r)));
            }
        }
        self.live += triples.len();
        drop(scratch_held);
        let now = self.heap_bytes();
        debug_assert!(
            self.held.bytes() >= now,
            "commit_batch under-admitted: held={} < heap={}",
            self.held.bytes(),
            now
        );
        self.held.shrink(self.held.bytes() - now);
    }

    /// Mark a live derived triple dead using dead-bitmap capacity already pre-admitted
    /// and reserved by [`commit_batch`](Self::commit_batch).
    pub(crate) fn kill_admitted(&mut self, t: &Triple) -> bool {
        let tier = &self.tier;
        let Some(&i) = self.index[shard3(t)].find(hash3(t), |&r| tier.eq(r, t)) else {
            return false;
        };
        debug_assert_eq!(self.tier.dead_growth(i), (0, 0));
        let tier = &self.tier;
        self.index[shard3(t)]
            .find_entry(hash3(t), |&r| tier.eq(r, t))
            .expect("exclusive row stayed present")
            .remove();
        self.tier.kill(i);
        self.live -= 1;
        true
    }

    /// Set a derived fact's explicit flag using flag-bitmap capacity already pre-admitted
    /// and reserved by [`commit_batch`](Self::commit_batch).
    pub(crate) fn set_flag_admitted(&mut self, id: u32, on: bool) {
        if on {
            debug_assert_eq!(self.tier.flag_growth(id), (0, 0));
        }
        self.tier.set_flag(id, on);
    }

    #[cfg(test)]
    pub(crate) fn shard_of(t: &Triple) -> usize {
        shard3(t)
    }

    #[cfg(test)]
    pub(crate) fn index_shard_stats(&self, s: usize) -> (usize, usize, usize) {
        let t = &self.index[s];
        (t.len(), t.capacity(), t.allocation_size())
    }

    /// Protect the derived facts from id `floor` on from compaction, until the next call:
    /// the engine sets it to the start of each iteration's delta, so that the runs the
    /// iteration reads in part are never merged with older ones.
    pub fn set_compaction_floor(&mut self, floor: u32) {
        self.tier.set_compaction_floor(floor);
    }

    /// Add facts in one batch. A `batch` added between runs may be the delta a later run
    /// starts from, so it lowers the compaction floor to its first id, and the engine's
    /// merges set the floor themselves. Without `index`, the new facts wait for
    /// [`index_pending`](Self::index_pending) to enter the orders.
    fn add_rows(
        &mut self,
        ts: impl IntoIterator<Item = Triple>,
        strict: bool,
        batch: bool,
        index: bool,
    ) -> Result<usize, BudgetFailure> {
        let start = self.tier.count();
        let budget = self.held.budget().clone();
        let mut m = Meter::new(&budget, strict);
        let r = (|| {
            let Graph { index, tier, .. } = &mut *self;
            for t in ts {
                let h = hash3(&t);
                let tbl = &mut index[shard3(&t)];
                if tbl.find(h, |&r| tier.eq(r, &t)).is_none() {
                    tier.admit_ids(1)?;
                    let (rel_grow, rel_old) = tier.rel_growth(t[1]);
                    m.add(rel_grow)?;
                    let old = tier.capacity();
                    let next = if tier.count() == old {
                        (old * 2).max(16)
                    } else {
                        old
                    };
                    if let Some(plan) = tier.plan_rows(next, || rows::fits(&t)) {
                        let prior = old * tier.row_width();
                        m.add(plan.bytes())?;
                        tier.apply_rows(plan);
                        m.sub(prior);
                    }
                    if tbl.len() == tbl.capacity() {
                        let old_bytes = tbl.allocation_size();
                        let charge = shard_reserve_charge(tbl, 1);
                        if charge > 0 {
                            m.add(charge)?;
                        }
                        tbl.reserve(1, |&r| hash3(&tier.triple(r)));
                        let new_bytes = tbl.allocation_size();
                        let expected = old_bytes + charge;
                        debug_assert!(
                            expected >= new_bytes,
                            "add_rows shard under-admitted: old={old_bytes} charge={charge} new={new_bytes}"
                        );
                        m.sub(expected - new_bytes);
                    }
                    let id = tier.len();
                    tier.push(t);
                    m.sub(rel_old);
                    tbl.insert_unique(h, id, |&r| hash3(&tier.triple(r)));
                }
            }
            Ok(())
        })();
        let new = self.tier.count() - start;
        self.live += new;
        let r = r.and_then(|()| {
            self.index_from(start, index, &mut m, &|| false)
                .map_err(IndexError::unstopped)
        });
        if batch && new > 0 {
            self.tier.lower_floor(self.offset() + start as u32);
        }
        self.held.adopt(m.into_bytes());
        // after an error the graph is unusable, and settling would charge what was
        // allocated beyond the failed charge, past the limit
        let r = r.and_then(|()| {
            if strict {
                self.try_settle()
            } else {
                self.settle()
            }
        });
        r.map(|()| new)
    }

    /// Merge the outputs of an iteration, in order: each triple that is not in the graph
    /// yet, the base tier included, gets the next id, in the order of its first
    /// occurrence. Returns the number of new triples. Deduplication and the index updates
    /// run with one task per shard.
    ///
    /// `outs_held` holds the charge of the outputs, released when they are dropped. The
    /// merge's own buffers, and the growth of the graph, are charged before they are
    /// allocated; a charge past the limit fails the merge, and the graph is unusable
    /// after an error.
    pub fn merge(&mut self, outs: Vec<Vec<Triple>>, outs_held: Held) -> anyhow::Result<usize> {
        let n = self.merge_charged(outs, outs_held, true, &|| false)?;
        self.try_settle()?;
        Ok(n)
    }

    /// [`merge`](Self::merge), whose indexing of a large batch fails with `stop_error`
    /// once `stopped`.
    pub fn merge_controlled(
        &mut self,
        outs: Vec<Vec<Triple>>,
        outs_held: Held,
        stopped: &(dyn Fn() -> bool + Sync),
        stop_error: impl Fn() -> anyhow::Error,
    ) -> anyhow::Result<usize> {
        let n = self
            .merge_charged(outs, outs_held, true, stopped)
            .map_err(|e| {
                if e.is::<IndexStopped>() {
                    stop_error()
                } else {
                    e
                }
            })?;
        self.try_settle()?;
        Ok(n)
    }

    /// [`merge`](Self::merge) of one batch of a larger whole, such as a closure that an
    /// operator emits in batches: the new facts enter the columns and the triple index,
    /// which deduplicates the next batch against them, and wait for
    /// [`index_pending`](Self::index_pending) to enter the orders as one run per order,
    /// as one merge of the whole would have added them. No probe may read the graph
    /// before that, so the caller keeps it to itself meanwhile.
    pub fn merge_unindexed(&mut self, out: Vec<Triple>, out_held: Held) -> anyhow::Result<usize> {
        let n = self.merge_charged(vec![out], out_held, false, &|| false)?;
        self.try_settle()?;
        Ok(n)
    }

    /// Append a sequence of globally distinct, already probed outputs in
    /// admission order. Keep their joint reservation through the last append.
    pub fn append_admitted(
        &mut self,
        outputs: impl IntoIterator<Item = Vec<Triple>>,
        held: Held,
        cancelled: impl Fn() -> bool + Sync,
        stop_error: impl Fn() -> anyhow::Error,
    ) -> anyhow::Result<()> {
        for out in outputs {
            for chunk in out.chunks(4096) {
                if cancelled() {
                    return Err(stop_error());
                }
                self.append_unique_unindexed(chunk, Held::new(held.budget()))?;
            }
        }
        drop(held);
        self.index_pending_controlled(&cancelled)
            .map_err(|e| match e {
                IndexError::Stopped => stop_error(),
                e => e.into(),
            })
    }

    /// Fast path of [`merge_unindexed`](Self::merge_unindexed) for a batch whose triples
    /// are already guaranteed distinct from each other and absent from both the base tier
    /// and the derived tier (such as the missing pairs emitted by a closure operator).
    ///
    /// Skips hash-table batch deduplication and base-tier probing, charging only the tier
    /// row growth, triple-index shard growth, and (for parallel batches) 4-byte shard row
    /// IDs before allocating.
    pub fn append_unique_unindexed(
        &mut self,
        out: impl AsRef<[Triple]>,
        out_held: Held,
    ) -> anyhow::Result<usize> {
        let rows = out.as_ref();
        let new = rows.len();
        if new == 0 {
            drop(out_held);
            return Ok(0);
        }
        let start = self.tier.count();
        let first_id = self.len();
        self.tier.admit_ids(new)?;
        let budget = self.held.budget().clone();
        let mut commit_held = Held::new(&budget);
        let mut scratch_held = Held::new(&budget);
        let shard_counts = if new >= PAR_MIN {
            rows.par_chunks(16_384)
                .fold(
                    || [0usize; SHARDS],
                    |mut counts, chunk| {
                        for t in chunk {
                            counts[shard3(t)] += 1;
                        }
                        counts
                    },
                )
                .reduce(
                    || [0usize; SHARDS],
                    |mut a, b| {
                        for (x, y) in a.iter_mut().zip(b) {
                            *x += y;
                        }
                        a
                    },
                )
        } else {
            let mut counts = [0usize; SHARDS];
            for t in rows {
                counts[shard3(t)] += 1;
            }
            counts
        };
        let cap = self.tier.capacity();
        let end_count = start.checked_add(new).ok_or_else(|| budget.overflow())?;
        let next = if end_count > cap {
            end_count.max(cap.saturating_mul(2))
        } else {
            cap
        };
        let row_plan = self.tier.plan_rows(next, || rows.iter().all(rows::fits));
        let mut commit_grow = row_plan.map_or(0, rows::Plan::bytes);
        for (tbl, &cnt) in self.index.iter().zip(&shard_counts) {
            if cnt > 0 {
                commit_grow = commit_grow
                    .checked_add(shard_reserve_charge(tbl, cnt))
                    .ok_or_else(|| budget.overflow())?;
            }
        }
        // Pre-admit any relation-table growth in `self.tier` before mutating graph state.
        let p0 = rows[0][1];
        let rel_grow = if rows.iter().all(|t| t[1] == p0) {
            self.tier.rel_growth(p0).0
        } else {
            let mut new_preds: FxHashSet<u64> = FxHashSet::default();
            let mut first_new: Option<u64> = None;
            for t in rows {
                let p = t[1];
                if self.tier.rel(p).is_none() && !new_preds.contains(&p) {
                    if new_preds.len() == new_preds.capacity() {
                        let before = new_preds.capacity();
                        let want = (before * 2).max(16);
                        let new_b = table_bytes(want, size_of::<u64>());
                        let old_b = table_bytes(before, size_of::<u64>());
                        scratch_held.try_grow(new_b)?;
                        new_preds.reserve(want - new_preds.len());
                        let actual_b = table_bytes(new_preds.capacity(), size_of::<u64>());
                        if actual_b > new_b {
                            scratch_held.try_grow(actual_b - new_b)?;
                        }
                        scratch_held.shrink(old_b);
                    }
                    new_preds.insert(p);
                    if first_new.is_none() {
                        first_new = Some(p);
                    }
                }
            }
            let k = new_preds.len();
            drop(new_preds);
            scratch_held.shrink(scratch_held.bytes());
            match k {
                0 => 0,
                1 => self.tier.rel_growth(first_new.expect("one new pred")).0,
                _ => {
                    let n1 = self
                        .tier
                        .predicate_count()
                        .checked_add(k)
                        .ok_or_else(|| budget.overflow())?;
                    let vec_cap = n1
                        .checked_next_power_of_two()
                        .ok_or_else(|| budget.overflow())?
                        .max(4);
                    let vec_bytes = vec_cap
                        .checked_mul(size_of::<crate::tier::Rel>() + size_of::<u64>())
                        .and_then(|b| b.checked_mul(2))
                        .ok_or_else(|| budget.overflow())?;
                    let map_bytes = table_bytes(table_capacity(n1), size_of::<(u64, u32)>())
                        .checked_mul(2)
                        .ok_or_else(|| budget.overflow())?;
                    vec_bytes
                        .checked_add(map_bytes)
                        .ok_or_else(|| budget.overflow())?
                        .max(self.tier.rel_growth(first_new.expect("first new pred")).0)
                }
            }
        };
        commit_grow = commit_grow
            .checked_add(rel_grow)
            .ok_or_else(|| budget.overflow())?;
        let scratch_grow = if new >= PAR_MIN {
            new.checked_mul(size_of::<u32>())
                .and_then(|b| b.checked_add(SHARDS * size_of::<Vec<u32>>()))
                .ok_or_else(|| budget.overflow())?
        } else {
            0
        };
        commit_held.try_grow(commit_grow)?;
        scratch_held.try_grow(scratch_grow)?;
        // All fallible memory admission is complete; graph mutations below are infallible.
        if let Some(plan) = row_plan {
            self.tier.apply_rows(plan);
        }
        for &t in rows {
            self.tier.push(t);
        }
        drop(out);
        drop(out_held);
        if new < PAR_MIN {
            let tier = &self.tier;
            for (tbl, &cnt) in self.index.iter_mut().zip(&shard_counts) {
                if cnt > 0 {
                    tbl.reserve(cnt, |&x| hash3(&tier.triple(x)));
                }
            }
            for i in 0..new as u32 {
                let r = first_id + i;
                let t = tier.triple(r);
                let h = hash3(&t);
                let tbl = &mut self.index[shard3(&t)];
                debug_assert!(
                    tbl.find(h, |&x| tier.eq(x, &t)).is_none(),
                    "append_unique_unindexed received duplicate derived triple"
                );
                tbl.insert_unique(h, r, |&x| hash3(&tier.triple(x)));
            }
        } else {
            let mut by_shard: Vec<Vec<u32>> = shard_counts
                .iter()
                .map(|&c| Vec::with_capacity(c))
                .collect();
            for i in 0..new as u32 {
                let r = first_id + i;
                let t = self.tier.triple(r);
                by_shard[shard3(&t)].push(r);
            }
            let tier = &self.tier;
            self.index
                .par_iter_mut()
                .zip(by_shard.par_iter())
                .for_each(|(tbl, ids)| {
                    if ids.is_empty() {
                        return;
                    }
                    let hasher = |&r: &u32| hash3(&tier.triple(r));
                    tbl.reserve(ids.len(), hasher);
                    for &r in ids {
                        let t = tier.triple(r);
                        let h = hash3(&t);
                        debug_assert!(
                            tbl.find(h, |&x| tier.eq(x, &t)).is_none(),
                            "append_unique_unindexed received duplicate derived triple"
                        );
                        tbl.insert_unique(h, r, hasher);
                    }
                });
            drop(by_shard);
        }
        self.live += new;
        self.pending = Some(self.pending.map_or(start, |p| p.min(start)));
        // Transfer retained credit directly into `self.held` before releasing scratch,
        // then settle downward so no concurrent consumer can steal credit mid-commit.
        self.held.absorb(commit_held);
        drop(scratch_held);
        let now = self.heap_bytes();
        debug_assert!(
            self.held.bytes() >= now,
            "append_unique_unindexed under-admitted: held={} < heap={}",
            self.held.bytes(),
            now
        );
        self.held.shrink(self.held.bytes().saturating_sub(now));
        Ok(new)
    }

    /// Sort the facts [`merge_unindexed`](Self::merge_unindexed) appended into their
    /// relations' orders, charging the sort's scratch and the runs first.
    #[cfg(test)]
    pub fn index_pending(&mut self) -> Result<(), BudgetFailure> {
        self.index_pending_controlled(&|| false)
            .map_err(IndexError::unstopped)
    }

    /// Sort the facts [`merge_unindexed`](Self::merge_unindexed) appended into their
    /// relations' orders, charging the sort's scratch and the runs first, and failing once
    /// `stopped`. The graph is unusable after an error.
    pub fn index_pending_controlled(
        &mut self,
        stopped: &(dyn Fn() -> bool + Sync),
    ) -> Result<(), IndexError> {
        let Some(start) = self.pending.take() else {
            return Ok(());
        };
        let budget = self.held.budget().clone();
        let mut m = Meter::new(&budget, true);
        let r = self.tier.index_new_controlled(start, &mut m, stopped);
        self.held.adopt(m.into_bytes());
        r?;
        Ok(self.try_settle()?)
    }

    /// Index the facts from column index `start` on, or note them as pending.
    fn index_from(
        &mut self,
        start: usize,
        index: bool,
        m: &mut Meter<'_>,
        stopped: &(dyn Fn() -> bool + Sync),
    ) -> Result<(), IndexError> {
        if index {
            debug_assert!(self.pending.is_none(), "a merge over an unindexed tail");
            self.tier.index_new_controlled(start, m, stopped)
        } else {
            self.pending = Some(self.pending.map_or(start, |p| p.min(start)));
            Ok(())
        }
    }

    fn merge_charged(
        &mut self,
        mut outs: Vec<Vec<Triple>>,
        outs_held: Held,
        index: bool,
        stopped: &(dyn Fn() -> bool + Sync),
    ) -> anyhow::Result<usize> {
        outs.retain(|o| !o.is_empty());
        let total: usize = outs.iter().map(Vec::len).sum();
        if (total < PAR_MIN && self.base.is_none())
            || outs.len() >= u32::MAX as usize
            || outs.iter().any(|o| o.len() >= u32::MAX as usize)
        {
            let n = self.add_rows(outs.into_iter().flatten(), true, false, index)?;
            drop(outs_held);
            return Ok(n);
        }
        let budget = self.held.budget().clone();
        // the merge's working buffers, released when it ends
        let mut work = Held::new(&budget);
        let t0 = std::time::Instant::now();
        // a candidate is named by its output and its place there; `offsets` give its
        // position in the order of the outputs
        let mut offsets = Vec::with_capacity(outs.len() + 1);
        let mut n = 0;
        for o in &outs {
            offsets.push(n);
            n += o.len();
        }
        offsets.push(n);
        let outs_ref = &outs;
        let get = |h: u64| outs_ref[(h >> 32) as usize][(h as u32) as usize];
        let offsets_ref = &offsets;
        let gpos = |h: u64| offsets_ref[(h >> 32) as usize] + (h as u32) as usize;
        let threads = rayon::current_num_threads().max(1);
        // contiguous groups of outputs with about `piece` candidates each
        let piece = total.div_ceil(threads * 4).max(4096);
        let mut groups: Vec<(usize, usize)> = Vec::new();
        let mut from = 0;
        for i in 0..outs.len() {
            if offsets[i + 1] - offsets[from] >= piece || i + 1 == outs.len() {
                groups.push((from, i + 1));
                from = i + 1;
            }
        }
        // the candidates of each group by shard: a name of 8 bytes per candidate, in
        // buffers that may double
        work.try_grow(
            2 * total * size_of::<u64>() + groups.len() * SHARDS * size_of::<Vec<u64>>(),
        )?;
        let buckets: Vec<Vec<Vec<u64>>> = groups
            .par_iter()
            .map(|&(a, z)| {
                let mut b: Vec<Vec<u64>> = vec![Vec::new(); SHARDS];
                for (i, o) in outs_ref.iter().enumerate().take(z).skip(a) {
                    for (j, t) in o.iter().enumerate() {
                        b[shard3(t)].push(((i as u64) << 32) | j as u64);
                    }
                }
                b
            })
            .collect();
        let t_bucket = std::time::Instant::now();
        let base = self.base.clone();
        let buckets_ref = &buckets;
        let tier = &self.tier;
        let budget_ref = &*budget;
        // per shard: the first occurrence of each triple that is new, in position order,
        // those of them the base tier may hold, those whose predicate and object decide
        // it, and the bytes charged for them
        type Dedup = Result<(Vec<u64>, Vec<u64>, Vec<u64>, usize), BudgetFailure>;
        let deduped: Vec<Dedup> = self
            .index
            .par_iter()
            .zip(self.in_base.par_iter())
            .enumerate()
            .map(|(s, (tbl, known))| {
                let mut m = Meter::new(budget_ref, true);
                let c: usize = buckets_ref.iter().map(|b| b[s].len()).sum();
                // the batch's table, sized for every candidate of the shard, and the
                // buffers of the kept ones and of the two kinds of probes
                let batch_bytes = table_bytes(table_capacity(c), size_of::<u64>());
                m.add(batch_bytes + 3 * c * size_of::<u64>())?;
                let mut batch: HashTable<u64> = HashTable::with_capacity(c);
                let mut kept: Vec<u64> = Vec::with_capacity(c);
                for b in buckets_ref {
                    for &h in &b[s] {
                        let t = get(h);
                        if !known.is_empty() && known.contains(&t) {
                            continue;
                        }
                        let hash = hash3(&t);
                        if tbl.find(hash, |&r| tier.eq(r, &t)).is_some() {
                            continue;
                        }
                        if let hashbrown::hash_table::Entry::Vacant(v) =
                            batch.entry(hash, |&x| get(x) == t, |&x| hash3(&get(x)))
                        {
                            v.insert(h);
                            kept.push(h);
                        }
                    }
                }
                drop(batch);
                m.sub(batch_bytes);
                let (mut maybe, mut pairs) = (Vec::new(), Vec::new());
                if let Some(b) = &base {
                    // the probe filter's table: an entry per kept candidate at most
                    let filter = table_bytes(table_capacity(kept.len()), 24);
                    m.add(filter)?;
                    maybe.reserve_exact(kept.len());
                    pairs.reserve_exact(kept.len());
                    let mut f = ProbeFilter::default();
                    for &h in &kept {
                        match b.classify(&get(h), &mut f) {
                            Probe::No => {}
                            Probe::Maybe => maybe.push(h),
                            Probe::Pair => pairs.push(h),
                        }
                    }
                    drop(f);
                    m.sub(filter);
                }
                Ok((kept, maybe, pairs, m.into_bytes()))
            })
            .collect();
        let mut kept: Vec<Vec<u64>> = Vec::with_capacity(SHARDS);
        let mut maybe: Vec<Vec<u64>> = Vec::with_capacity(SHARDS);
        let mut pairs: Vec<Vec<u64>> = Vec::with_capacity(SHARDS);
        let mut first_err = None;
        for d in deduped {
            match d {
                Ok((k, mb, pr, bytes)) => {
                    work.adopt(bytes);
                    kept.push(k);
                    maybe.push(mb);
                    pairs.push(pr);
                }
                Err(e) => {
                    first_err.get_or_insert(e);
                }
            }
        }
        if let Some(e) = first_err {
            return Err(e.into());
        }
        drop(buckets);
        // the candidates whose predicate has few objects in the store are probed when the
        // store has their predicate and object, which is counted once per distinct pair
        // of the merge, in parallel
        if let Some(b) = &base {
            let n: usize = pairs.iter().map(Vec::len).sum();
            if n > 0 {
                work.try_grow(n * (size_of::<(u64, u64)>() + 1))?;
                // allocated at the size charged: a collect from the flattened shards would
                // grow by doubling
                let mut list: Vec<(u64, u64)> = Vec::with_capacity(n);
                list.extend(pairs.iter().flatten().map(|&h| {
                    let t = get(h);
                    (t[1], t[2])
                }));
                list.par_sort_unstable();
                list.dedup();
                let any: Vec<bool> = list.par_iter().map(|&(p, o)| b.po_any(p, o)).collect();
                for (mb, pr) in maybe.iter_mut().zip(&pairs) {
                    for &h in pr {
                        let t = get(h);
                        if list.binary_search(&(t[1], t[2])).is_ok_and(|i| any[i]) {
                            mb.push(h);
                        }
                    }
                }
            }
        }
        drop(pairs);
        // the new triples that are in the base tier: probed in key order, a contiguous
        // range of keys per task, so that each task reads few blocks
        if let Some(base) = &base {
            let probes: usize = maybe.iter().map(Vec::len).sum();
            // the probe list, its triples and answers, the found names and those of them
            // by shard
            work.try_grow(
                probes * (size_of::<(Triple, u64)>() + size_of::<Triple>() + 4 * size_of::<u64>()),
            )?;
            let mut probe: Vec<(Triple, u64)> = Vec::with_capacity(probes);
            probe.extend(maybe.iter().flatten().map(|&h| (get(h), h)));
            drop(maybe);
            probe.par_sort_unstable();
            let ts: Vec<Triple> = probe.iter().map(|x| x.0).collect();
            let found = base.contains_sorted(&ts)?;
            drop(ts);
            let mut gone: Vec<u64> = probe
                .iter()
                .zip(found)
                .filter(|x| x.1)
                .map(|x| x.0.1)
                .collect();
            drop(probe);
            if !gone.is_empty() {
                gone.sort_unstable();
                let mut by_shard: Vec<Vec<u64>> = vec![Vec::new(); SHARDS];
                for &h in &gone {
                    by_shard[shard3(&get(h))].push(h);
                }
                let gone_ref = &gone;
                // the cache of base facts grows to its fixed size at most
                let grow: usize = self
                    .in_base
                    .iter()
                    .zip(&by_shard)
                    .filter(|(k, g)| !g.is_empty() && k.capacity() < IN_BASE_SHARD)
                    .map(|_| table_bytes(table_capacity(IN_BASE_SHARD), size_of::<Triple>()))
                    .sum();
                work.try_grow(grow)?;
                self.in_base
                    .par_iter_mut()
                    .zip(kept.par_iter_mut())
                    .zip(by_shard.par_iter())
                    .for_each(|((known, ks), g)| {
                        if g.is_empty() {
                            return;
                        }
                        for &h in g {
                            if known.len() >= IN_BASE_SHARD {
                                known.clear();
                            }
                            known.insert(get(h));
                        }
                        ks.retain(|h| gone_ref.binary_search(h).is_err());
                    });
            }
        }
        let t_dedup = std::time::Instant::now();
        // the kept positions as a bitset with a running count per word: a position's
        // rank among them is its new id
        let words = total.div_ceil(64);
        work.try_grow(words * (size_of::<u64>() + size_of::<u32>()))?;
        let mut bits = vec![0u64; words];
        for k in &kept {
            for &h in k {
                let p = gpos(h);
                bits[p / 64] |= 1 << (p % 64);
            }
        }
        let first_id = self.len();
        let mut before = Vec::with_capacity(words);
        let mut n = 0u32;
        for w in &bits {
            before.push(n);
            let Some(next_n) = n.checked_add(w.count_ones()) else {
                drop(outs_held);
                return Err(BudgetFailure::capacity(format!(
                    "derived tier row id space exhausted: {first_id} + batch exceeds u32::MAX"
                ))
                .into());
            };
            n = next_n;
        }
        let new = n as usize;
        self.tier.admit_ids(new)?;
        let start = self.tier.count();
        // the grown columns and index tables, while the old ones are alive; the columns
        // double at least, as `add_rows` grows them, since the operators merge a closure
        // in batches
        let mut grow = 0;
        let cap = self.tier.capacity();
        let next = if start + new > cap {
            (start + new).max(cap * 2)
        } else {
            cap
        };
        let row_plan = self
            .tier
            .plan_rows(next, || kept.iter().flatten().all(|&h| rows::fits(&get(h))));
        if let Some(plan) = row_plan {
            grow += plan.bytes();
        }
        for (tbl, ks) in self.index.iter().zip(&kept) {
            grow += shard_reserve_charge(tbl, ks.len());
        }
        work.try_grow(grow)?;
        if let Some(plan) = row_plan {
            self.tier.apply_rows(plan);
        }
        let mut item = 0;
        for (i, &w) in bits.iter().enumerate() {
            let mut w = w;
            while w != 0 {
                let p = i * 64 + w.trailing_zeros() as usize;
                while p >= offsets[item + 1] {
                    item += 1;
                }
                let t = outs[item][p - offsets[item]];
                let (rel_grow, rel_old) = self.tier.rel_growth(t[1]);
                work.try_grow(rel_grow)?;
                self.tier.push(t);
                work.shrink(rel_old);
                w &= w - 1;
            }
        }
        drop(outs);
        drop(outs_held);
        // the new facts in the triple index
        let (bits_ref, before_ref) = (&bits, &before);
        let tier = &self.tier;
        let gpos = |h: u64| offsets_ref[(h >> 32) as usize] + (h as u32) as usize;
        self.index
            .par_iter_mut()
            .zip(kept.par_iter())
            .for_each(|(tbl, ks)| {
                let hasher = |&r: &u32| hash3(&tier.triple(r));
                tbl.reserve(ks.len(), hasher);
                for &h in ks {
                    let p = gpos(h);
                    let (w, b) = (p / 64, p % 64);
                    let r =
                        first_id + before_ref[w] + (bits_ref[w] & ((1u64 << b) - 1)).count_ones();
                    tbl.insert_unique(hasher(&r), r, hasher);
                }
            });
        let t_rows = std::time::Instant::now();
        drop(kept);
        self.live += new;
        let mut m = Meter::new(&budget, true);
        let filled = self.index_from(start, index, &mut m, stopped);
        work.adopt(m.into_bytes());
        filled?;
        tracing::trace!(
            candidates = total,
            new,
            bucket_ms = (t_bucket - t0).as_millis() as u64,
            dedup_ms = (t_dedup - t_bucket).as_millis() as u64,
            rows_ms = (t_rows - t_dedup).as_millis() as u64,
            fill_ms = t_rows.elapsed().as_millis() as u64,
            "merge"
        );
        Ok(new)
    }

    #[cfg(test)]
    pub fn ensure_s_index(&mut self) {
        let _ = self.ensure_index(true, false);
    }

    /// Build the order by subject (`subjects`) or by object over the whole derived tier
    /// if it is missing, its growth charged before it is allocated: with `strict`,
    /// failing past the limit.
    pub fn ensure_index(&mut self, subjects: bool, strict: bool) -> Result<(), BudgetFailure> {
        if self.tier.has_order(subjects) {
            return Ok(());
        }
        let budget = self.held.budget().clone();
        let mut meter = Meter::new(&budget, strict);
        let r = self.tier.ensure_order(subjects, &mut meter);
        self.held.adopt(meter.into_bytes());
        r?;
        self.settle()
    }

    /// The shape of the triple index, for the trace of an iteration: the sum of the
    /// shards' capacities, the sum of their lengths, and the largest and the smallest
    /// capacity of one shard.
    pub fn index_shape(&self) -> (usize, usize, usize, usize) {
        let caps = self.index.iter().map(|t| t.capacity());
        (
            caps.clone().sum(),
            self.index.iter().map(|t| t.len()).sum(),
            caps.clone().max().unwrap_or(0),
            caps.min().unwrap_or(0),
        )
    }

    /// The id of a live derived triple.
    #[inline]
    pub fn position(&self, t: &Triple) -> Option<u32> {
        self.index[shard3(t)]
            .find(hash3(t), |&r| self.tier.eq(r, t))
            .copied()
    }

    /// Whether a triple is a fact of either tier, propagating base-tier read errors.
    pub fn try_contains(&self, t: &Triple) -> anyhow::Result<bool> {
        if self.position(t).is_some() {
            return Ok(true);
        }
        match self.base.as_ref() {
            Some(b) => b.contains(t),
            None => Ok(false),
        }
    }

    /// Whether a triple is a fact of either tier, for tests whose base tier is readable.
    #[cfg(test)]
    pub fn contains(&self, t: &Triple) -> bool {
        self.try_contains(t).expect("the base tier is readable")
    }

    /// Whether a triple is known: a derived fact, or one a merge found in the base
    /// tier. Facts of the base tier that no merge met are not known.
    #[inline]
    pub fn known(&self, t: &Triple) -> bool {
        self.position(t).is_some() || (self.base.is_some() && self.in_base[shard3(t)].contains(t))
    }

    /// Whether id `i` holds a live fact.
    #[inline]
    pub fn alive(&self, i: u32) -> bool {
        i < self.offset() || self.tier.alive(i)
    }

    /// Mark a live derived triple dead; returns false if the triple is not live.
    pub fn kill(&mut self, t: &Triple) -> Result<bool, BudgetFailure> {
        let tier = &self.tier;
        let Some(&i) = self.index[shard3(t)].find(hash3(t), |&r| tier.eq(r, t)) else {
            return Ok(false);
        };
        // a few bits per fact, charged as they grow: no fact or index changes before
        // the storage of its dead bit is backed
        let (grow, old) = self.tier.dead_growth(i);
        self.held.try_grow(grow)?;
        let tier = &self.tier;
        self.index[shard3(t)]
            .find_entry(hash3(t), |&r| tier.eq(r, t))
            .expect("exclusive row stayed present")
            .remove();
        self.tier.kill(i);
        self.held.shrink(old);
        self.live -= 1;
        Ok(true)
    }

    /// Number of dead derived facts.
    pub fn dead_rows(&self) -> u32 {
        self.tier.dead_rows()
    }

    /// Number of live derived triples.
    pub fn live(&self) -> usize {
        self.live
    }

    /// The live derived facts that are triples: [`live`](Self::live) without the facts of
    /// declared relations, which a graph without relations does not count again.
    pub(crate) fn live_triples(&self) -> usize {
        if !self.relations {
            return self.live;
        }
        self.live_facts()
            .filter(|t| !crate::ir::lower::is_key(t[1]))
            .count()
    }

    /// Whether derived fact `id` is flagged explicit (see [`crate::incremental::Closure`]).
    #[inline]
    pub fn flagged(&self, id: u32) -> bool {
        id >= self.offset() && self.tier.flagged(id)
    }

    /// Flag derived fact `id` explicit or not, charging the growth of the flags before it
    /// is allocated, and with `strict` failing when it does not fit.
    pub fn set_flag_with(&mut self, id: u32, on: bool, strict: bool) -> Result<(), BudgetFailure> {
        let (grow, old) = self.tier.flag_growth(id);
        if grow > 0 {
            if !on {
                return Ok(());
            }
            if strict {
                self.held.try_grow(grow)?;
            } else {
                self.held.grow(grow)?;
            }
        }
        self.tier.set_flag(id, on);
        self.held.shrink(old);
        Ok(())
    }

    /// Candidate derived ids for a pattern with the given bound positions, restricted
    /// to ids `[lo, hi)`. The result may be a superset (callers re-check every
    /// component). The base tier's facts are read with [`Base::for_each`].
    pub fn cands(
        &self,
        s: Option<u64>,
        p: Option<u64>,
        o: Option<u64>,
        lo: u32,
        hi: u32,
    ) -> Cands<'_> {
        debug_assert!(self.pending.is_none(), "a probe over an unindexed tail");
        let lo = lo.max(self.offset());
        if lo >= hi {
            return Cands::empty();
        }
        if let (Some(s), Some(p), Some(o)) = (s, p, o) {
            let t = [s, p, o];
            return match self.index[shard3(&t)].find(hash3(&t), |&r| self.tier.eq(r, &t)) {
                Some(i) if *i >= lo && *i < hi => Cands::ids(std::slice::from_ref(i)),
                _ => Cands::empty(),
            };
        }
        self.tier.cands(s, p, o, lo, hi)
    }

    /// Like [`cands`](Self::cands), pre-admitting any candidate-list heap spill into `held`
    /// before allocating and returning `(cands, spilled_bytes)`.
    pub fn try_cands_charged(
        &self,
        s: Option<u64>,
        p: Option<u64>,
        o: Option<u64>,
        lo: u32,
        hi: u32,
        held: &mut Held,
    ) -> Result<(Cands<'_>, usize), BudgetFailure> {
        debug_assert!(self.pending.is_none(), "a probe over an unindexed tail");
        let lo = lo.max(self.offset());
        if lo >= hi {
            return Ok((Cands::empty(), 0));
        }
        if let (Some(s), Some(p), Some(o)) = (s, p, o) {
            let t = [s, p, o];
            return Ok((
                match self.index[shard3(&t)].find(hash3(&t), |&r| self.tier.eq(r, &t)) {
                    Some(i) if *i >= lo && *i < hi => Cands::ids(std::slice::from_ref(i)),
                    _ => Cands::empty(),
                },
                0,
            ));
        }
        self.tier.try_cands_charged(s, p, o, lo, hi, held)
    }

    /// Whether the range `[lo, hi)` includes the base tier.
    #[inline]
    pub fn reads_base(&self, lo: u32, hi: u32) -> bool {
        self.base.is_some() && lo < self.offset() && hi > 0
    }

    /// The number of predicates of the derived facts.
    pub fn predicate_count(&self) -> usize {
        self.tier.predicate_count()
    }

    /// Calls `f` with each predicate of a derived fact from id `lo` on.
    pub fn predicates_since(&self, lo: u32, f: impl FnMut(u64)) {
        self.tier.predicates_since(lo, f);
    }

    /// Number of triples with predicate `p` in `[lo, hi)` (an upper bound for the base
    /// tier, and dead facts counted).
    pub fn count_p(&self, p: u64, lo: u32, hi: u32) -> usize {
        debug_assert!(self.pending.is_none(), "a count over an unindexed tail");
        let base = match &self.base {
            Some(b) if self.reads_base(lo, hi) => b.count_p(p) as usize,
            _ => 0,
        };
        base + self.tier.count_p(p, lo, hi)
    }

    /// The derived facts from id `lo` on whose predicate is hidden (magic facts), dead
    /// ones included, which the limit of inferred facts does not count. The count is
    /// exact after a compaction drops dead facts from the indexes, since their rows stay.
    pub fn hidden_rows(&self, lo: u32) -> usize {
        let Some(h) = &self.hidden else {
            return 0;
        };
        self.tier
            .count_rows_where(lo, self.len(), |p| h.contains(&p))
    }

    /// The derived facts of declared relations from id `lo` on, dead ones included and
    /// hidden ones left out. They are internal rows, which the limit of inferred triples
    /// does not count and [`relation_row_bound`] bounds instead. The count is exact after
    /// a compaction drops dead rows from the indexes, such as the rows an `owl:sameAs`
    /// merge rewrote, so those rows never count as triples.
    pub fn relation_rows(&self, lo: u32) -> usize {
        if !self.relations {
            return 0;
        }
        let hidden = self.hidden.as_deref();
        self.tier.count_rows_where(lo, self.len(), |p| {
            crate::ir::lower::is_key(p) && !hidden.is_some_and(|h| h.contains(&p))
        })
    }

    /// The facts inferred from id `lo` on that are not hidden, dead ones included: the
    /// triples and the facts of declared relations together, which query-time reasoning's
    /// limit of derived facts counts.
    pub fn facts_since(&self, lo: u32) -> usize {
        ((self.len() - lo) as usize).saturating_sub(self.hidden_rows(lo))
    }

    /// The triples inferred from id `lo` on, without the hidden facts and the facts of
    /// declared relations.
    pub fn inferred_since(&self, lo: u32) -> usize {
        self.facts_since(lo).saturating_sub(self.relation_rows(lo))
    }

    /// (distinct subjects, distinct objects) of predicate `p`
    pub fn pstats(&self, p: u64) -> (u32, u32) {
        let (bs, bo) = self.base.as_ref().map_or((0, 0), |b| b.pstats(p));
        let (ds, dos) = self.tier.pstats(p);
        (
            (ds as u64 + bs).clamp(1, u32::MAX as u64) as u32,
            (dos as u64 + bo).clamp(1, u32::MAX as u64) as u32,
        )
    }

    pub fn distinct_predicates(&self) -> usize {
        let base = self.base.as_ref().map_or(0, |b| b.distinct_predicates());
        (base + self.tier.predicate_count()).max(1)
    }

    /// The size of the base tier now (an upper bound), which [`set_base`](Self::set_base)
    /// may have changed.
    fn base_len(&self) -> usize {
        self.base.as_ref().map_or(0, |b| b.len() as usize)
    }

    /// The facts of the base tier for an estimate: at least one with a base tier, and none
    /// without.
    pub fn base_facts(&self) -> u64 {
        self.base.as_ref().map_or(0, |b| b.len().max(1))
    }

    /// The facts an access to the ids `[lo, hi)` can read, dead ones included: the base
    /// tier's when the range includes it, and one per derived id.
    pub fn span(&self, lo: u32, hi: u32) -> u64 {
        let derived = u64::from(hi.saturating_sub(lo.max(self.offset())));
        if self.reads_base(lo, hi) {
            derived.saturating_add(self.base_facts())
        } else {
            derived
        }
    }

    /// The facts of both tiers, dead ones included, for an estimate.
    pub fn fact_count(&self) -> u64 {
        self.span(0, self.len())
    }

    pub fn distinct_subjects(&self) -> usize {
        let base = self.base_len() / 4;
        let mem = self
            .tier
            .distinct_subjects()
            .unwrap_or(self.tier.count() / 4);
        (base + mem).max(1)
    }

    pub fn distinct_objects(&self) -> usize {
        let base = self.base_len() / 4;
        let mem = self
            .tier
            .distinct_objects()
            .unwrap_or(self.tier.count() / 4);
        (base + mem).max(1)
    }

    /// Whether a live fact matching the pattern is among ids `< hi`, propagating
    /// base-tier read errors.
    pub fn exists(
        &self,
        memo: &mut Memo,
        s: Option<u64>,
        p: Option<u64>,
        o: Option<u64>,
        hi: u32,
    ) -> anyhow::Result<bool> {
        let (s, p, o) = if let Some(eq) = &self.equiv {
            (
                s.map(|x| eq.rep(x)),
                p.map(|x| eq.rep(x)),
                o.map(|x| eq.rep(x)),
            )
        } else {
            (s, p, o)
        };
        if let Some(b) = &self.base
            && self.reads_base(0, hi)
        {
            if self.equiv.is_none() {
                if b.any(memo, s, p, o)? {
                    return Ok(true);
                }
            } else {
                let mut found = false;
                b.for_each_with(memo, s, p, o, |t| {
                    if self.base_triple_visible(&t) {
                        found = true;
                        false
                    } else {
                        true
                    }
                })?;
                if found {
                    return Ok(true);
                }
            }
        }
        Ok(self.cands(s, p, o, 0, hi).iter().any(|r| {
            if !self.alive(r) {
                return false;
            }
            let t = self.triple(r);
            s.is_none_or(|x| x == t[0])
                && p.map_or(!self.is_hidden(t[1]), |x| x == t[1])
                && o.is_none_or(|x| x == t[2])
        }))
    }

    /// Whether `t` is a live fact among ids `< hi`, propagating base-tier read errors.
    /// A fact present in the derived tier at row `>= hi` (such as a newly inserted
    /// explicit row appended at `start` during incremental saturation) did not hold before
    /// `hi` even when the new snapshot's base tier already holds it.
    pub fn try_holds_before(&self, memo: &mut Memo, t: &Triple, hi: u32) -> anyhow::Result<bool> {
        let ct;
        let t = if let Some(eq) = &self.equiv {
            if t[1] == eq.same_as_id() {
                return Ok(eq.same_as(t[0], t[2]) && (!eq.irreflexive() || t[0] != t[2]));
            }
            ct = eq.canonical(*t);
            &ct
        } else {
            t
        };
        match self.position(t) {
            Some(r) => Ok(r < hi),
            None => {
                if self.reads_base(0, hi)
                    && let Some(b) = self.base.as_ref()
                {
                    b.contains_with(memo, t)
                } else {
                    Ok(false)
                }
            }
        }
    }

    /// The objects of `(s p ?)` among ids `< hi`, the base tier's first and the derived
    /// ones in id order, so that the earliest derived value comes first whatever order
    /// the tier's runs hold them in. A base-tier read error is returned.
    pub fn objects(&self, memo: &mut Memo, s: u64, p: u64, hi: u32) -> anyhow::Result<Vec<u64>> {
        let mut out = Vec::new();
        if let Some(b) = &self.base
            && self.reads_base(0, hi)
        {
            b.for_each_with(memo, Some(s), Some(p), None, |t| {
                out.push(t[2]);
                true
            })?;
        }
        let mut derived: Vec<(u32, u64)> = Vec::new();
        for i in self.cands(Some(s), Some(p), None, 0, hi).iter() {
            if self.alive(i) {
                let t = self.triple(i);
                if t[0] == s && t[1] == p {
                    derived.push((i, t[2]));
                }
            }
        }
        derived.sort_unstable();
        out.extend(derived.into_iter().map(|x| x.1));
        Ok(out)
    }

    /// Call `f` with each object of `(s p ?)` among ids `< hi` until it returns
    /// `Ok(false)`, or return the error of `f` or of a base-tier read.
    pub fn each_object(
        &self,
        memo: &mut Memo,
        s: u64,
        p: u64,
        hi: u32,
        f: impl FnMut(u64) -> anyhow::Result<bool>,
    ) -> anyhow::Result<()> {
        self.each_end(memo, Some(s), p, None, hi, 2, f)
    }

    /// Call `f` with each subject of `(? p o)` among ids `< hi`, as
    /// [`Graph::each_object`] does.
    pub fn each_subject(
        &self,
        memo: &mut Memo,
        p: u64,
        o: u64,
        hi: u32,
        f: impl FnMut(u64) -> anyhow::Result<bool>,
    ) -> anyhow::Result<()> {
        self.each_end(memo, None, p, Some(o), hi, 0, f)
    }

    /// [`Graph::each_object`], metering every raw base-tier row and derived-tier candidate
    /// inspected before filtering through `meter`.
    pub(crate) fn each_object_metered(
        &self,
        memo: &mut Memo,
        s: u64,
        p: u64,
        hi: u32,
        meter: &mut dyn FnMut(u64) -> anyhow::Result<()>,
        f: impl FnMut(u64) -> anyhow::Result<bool>,
    ) -> anyhow::Result<()> {
        self.each_end_metered(memo, Some(s), p, None, hi, 2, meter, f)
    }

    /// [`Graph::each_subject`], metering every raw base-tier row and derived-tier candidate
    /// inspected before filtering through `meter`.
    pub(crate) fn each_subject_metered(
        &self,
        memo: &mut Memo,
        p: u64,
        o: u64,
        hi: u32,
        meter: &mut dyn FnMut(u64) -> anyhow::Result<()>,
        f: impl FnMut(u64) -> anyhow::Result<bool>,
    ) -> anyhow::Result<()> {
        self.each_end_metered(memo, None, p, Some(o), hi, 0, meter, f)
    }

    #[allow(clippy::too_many_arguments)]
    fn each_end_metered(
        &self,
        memo: &mut Memo,
        s: Option<u64>,
        p: u64,
        o: Option<u64>,
        hi: u32,
        at: usize,
        meter: &mut dyn FnMut(u64) -> anyhow::Result<()>,
        mut f: impl FnMut(u64) -> anyhow::Result<bool>,
    ) -> anyhow::Result<()> {
        if let Some(b) = &self.base
            && self.reads_base(0, hi)
        {
            let mut stop: Option<anyhow::Result<()>> = None;
            b.for_each_with_metered(memo, s, Some(p), o, meter, |t| {
                if !self.base_triple_visible(&t) {
                    return true;
                }
                match f(t[at]) {
                    Ok(true) => true,
                    Ok(false) => {
                        stop = Some(Ok(()));
                        false
                    }
                    Err(e) => {
                        stop = Some(Err(e));
                        false
                    }
                }
            })?;
            if let Some(r) = stop {
                return r;
            }
        }
        let mut pending: u64 = 0;
        for r in self.cands(s, Some(p), o, 0, hi).iter() {
            pending += 1;
            if pending >= 1024 {
                meter(std::mem::take(&mut pending))?;
            }
            if !self.alive(r) {
                continue;
            }
            let t = self.triple(r);
            if s.is_none_or(|x| x == t[0]) && t[1] == p && o.is_none_or(|x| x == t[2]) && !f(t[at])?
            {
                break;
            }
        }
        if pending > 0 {
            meter(pending)?;
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn each_end(
        &self,
        memo: &mut Memo,
        s: Option<u64>,
        p: u64,
        o: Option<u64>,
        hi: u32,
        at: usize,
        mut f: impl FnMut(u64) -> anyhow::Result<bool>,
    ) -> anyhow::Result<()> {
        if let Some(b) = &self.base
            && self.reads_base(0, hi)
        {
            let mut stop: Option<anyhow::Result<()>> = None;
            b.for_each_with(memo, s, Some(p), o, |t| {
                if !self.base_triple_visible(&t) {
                    return true;
                }
                match f(t[at]) {
                    Ok(true) => true,
                    Ok(false) => {
                        stop = Some(Ok(()));
                        false
                    }
                    Err(e) => {
                        stop = Some(Err(e));
                        false
                    }
                }
            })?;
            if let Some(r) = stop {
                return r;
            }
        }
        for r in self.cands(s, Some(p), o, 0, hi).iter() {
            if !self.alive(r) {
                continue;
            }
            let t = self.triple(r);
            if s.is_none_or(|x| x == t[0]) && t[1] == p && o.is_none_or(|x| x == t[2]) && !f(t[at])?
            {
                break;
            }
        }
        Ok(())
    }

    /// Members of an RDF list (`rdf:first` / `rdf:rest`), or `None` if `head` is not a
    /// well-formed list (missing links or cycles). A base-tier read error is returned
    /// rather than read as a missing link.
    pub fn list(
        &self,
        memo: &mut Memo,
        head: u64,
        first: u64,
        rest: u64,
        nil: u64,
        hi: u32,
    ) -> anyhow::Result<Option<Vec<u64>>> {
        self.list_filtered(memo, head, first, rest, nil, hi, false)
    }

    /// Like [`list`](Self::list), metering every raw base-tier store row inspected
    /// (including excluded-graph rows) via `meter` and propagating cancellation or read
    /// errors.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn list_metered(
        &self,
        memo: &mut Memo,
        head: u64,
        first: u64,
        rest: u64,
        nil: u64,
        hi: u32,
        meter: &mut dyn FnMut(u64) -> anyhow::Result<()>,
    ) -> anyhow::Result<Option<Vec<u64>>> {
        const MAX_LEN: usize = 1 << 20;
        let mut out = Vec::new();
        let mut cur = head;
        let mut seen = rustc_hash::FxHashSet::default();
        while cur != nil {
            if !seen.insert(cur) || out.len() > MAX_LEN {
                return Ok(None);
            }
            if (out.len() & 0xFF) == 0xFF {
                meter(0)?;
            }
            let Some(first_val) = self.first_object_metered(memo, cur, first, hi, false, meter)?
            else {
                return Ok(None);
            };
            out.push(first_val);
            let Some(next) = self.first_object_metered(memo, cur, rest, hi, false, meter)? else {
                return Ok(None);
            };
            cur = next;
        }
        Ok(Some(out))
    }

    /// Members of an RDF list reading only explicit (`base` and flagged) `rdf:first` and
    /// `rdf:rest` triples, ignoring unflagged derived rows (such as removed list triples
    /// temporarily held as deletion candidates).
    pub fn list_explicit(
        &self,
        memo: &mut Memo,
        head: u64,
        first: u64,
        rest: u64,
        nil: u64,
        hi: u32,
    ) -> anyhow::Result<Option<Vec<u64>>> {
        #[cfg(test)]
        self.list_probe.record_explicit_list_walk();
        self.list_filtered(memo, head, first, rest, nil, hi, true)
    }

    #[allow(clippy::too_many_arguments)]
    fn list_filtered(
        &self,
        memo: &mut Memo,
        head: u64,
        first: u64,
        rest: u64,
        nil: u64,
        hi: u32,
        explicit_only: bool,
    ) -> anyhow::Result<Option<Vec<u64>>> {
        const MAX_LEN: usize = 1 << 20;
        let mut out = Vec::new();
        let mut cur = head;
        let mut seen = rustc_hash::FxHashSet::default();
        while cur != nil {
            if !seen.insert(cur) || out.len() > MAX_LEN {
                return Ok(None);
            }
            // with several values (e.g. copies made by owl:sameAs replacement) the
            // earliest (asserted) one wins
            let Some(first_val) = self.first_object(memo, cur, first, hi, explicit_only)? else {
                return Ok(None);
            };
            out.push(first_val);
            let Some(next) = self.first_object(memo, cur, rest, hi, explicit_only)? else {
                return Ok(None);
            };
            cur = next;
        }
        Ok(Some(out))
    }

    /// The earliest object of `(s p ?)` among ids `< hi`, restricting derived rows to
    /// flagged-explicit ones when `explicit_only` is set.
    fn first_object(
        &self,
        memo: &mut Memo,
        s: u64,
        p: u64,
        hi: u32,
        explicit_only: bool,
    ) -> anyhow::Result<Option<u64>> {
        if let Some(b) = &self.base
            && self.reads_base(0, hi)
        {
            let mut found = None;
            b.for_each_with(memo, Some(s), Some(p), None, |t| {
                found = Some(t[2]);
                false
            })?;
            if found.is_some() {
                return Ok(found);
            }
        }
        let mut best: Option<(u32, u64)> = None;
        for i in self.cands(Some(s), Some(p), None, 0, hi).iter() {
            #[cfg(test)]
            self.list_probe.record_first_object_cand();
            if self.alive(i) && (!explicit_only || self.flagged(i)) {
                let t = self.triple(i);
                if t[0] == s && t[1] == p && best.is_none_or(|(bi, _)| i < bi) {
                    best = Some((i, t[2]));
                }
            }
        }
        Ok(best.map(|(_, o)| o))
    }

    /// Like [`first_object`](Self::first_object), routing base-tier lookups through
    /// `Base::for_each_with_metered` so excluded-graph rows observe cancellation.
    fn first_object_metered(
        &self,
        memo: &mut Memo,
        s: u64,
        p: u64,
        hi: u32,
        explicit_only: bool,
        meter: &mut dyn FnMut(u64) -> anyhow::Result<()>,
    ) -> anyhow::Result<Option<u64>> {
        if let Some(b) = &self.base
            && self.reads_base(0, hi)
        {
            let mut found = None;
            b.for_each_with_metered(memo, Some(s), Some(p), None, meter, |t| {
                found = Some(t[2]);
                false
            })?;
            if found.is_some() {
                return Ok(found);
            }
        }
        let mut best: Option<(u32, u64)> = None;
        for i in self.cands(Some(s), Some(p), None, 0, hi).iter() {
            #[cfg(test)]
            self.list_probe.record_first_object_cand();
            if self.alive(i) && (!explicit_only || self.flagged(i)) {
                let t = self.triple(i);
                if t[0] == s && t[1] == p && best.is_none_or(|(bi, _)| i < bi) {
                    best = Some((i, t[2]));
                }
            }
        }
        Ok(best.map(|(_, o)| o))
    }
}

#[cfg(test)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub(crate) enum ListProbePhase {
    Other = 0,
    Prepare = 1,
    Proof = 2,
    Replay = 3,
}

#[cfg(test)]
pub(crate) struct ListProbe {
    phase: std::sync::atomic::AtomicU8,
    first_object_cands: [std::sync::atomic::AtomicU64; 4],
    explicit_list_walks: [std::sync::atomic::AtomicU64; 4],
    list_override_hits: [std::sync::atomic::AtomicU64; 4],
    removed_list_checks: std::sync::atomic::AtomicU64,
}

#[cfg(test)]
impl Default for ListProbe {
    fn default() -> Self {
        Self {
            phase: std::sync::atomic::AtomicU8::new(ListProbePhase::Other as u8),
            first_object_cands: std::array::from_fn(|_| std::sync::atomic::AtomicU64::new(0)),
            explicit_list_walks: std::array::from_fn(|_| std::sync::atomic::AtomicU64::new(0)),
            list_override_hits: std::array::from_fn(|_| std::sync::atomic::AtomicU64::new(0)),
            removed_list_checks: std::sync::atomic::AtomicU64::new(0),
        }
    }
}

#[cfg(test)]
pub(crate) struct ListProbePhaseGuard<'a> {
    probe: &'a ListProbe,
    prev: u8,
}

#[cfg(test)]
impl Drop for ListProbePhaseGuard<'_> {
    fn drop(&mut self) {
        self.probe
            .phase
            .store(self.prev, std::sync::atomic::Ordering::Release);
    }
}

#[cfg(test)]
impl ListProbe {
    pub(crate) fn enter_phase(&self, phase: ListProbePhase) -> ListProbePhaseGuard<'_> {
        let prev = self
            .phase
            .swap(phase as u8, std::sync::atomic::Ordering::AcqRel);
        ListProbePhaseGuard { probe: self, prev }
    }

    #[inline]
    fn phase_idx(&self) -> usize {
        (self.phase.load(std::sync::atomic::Ordering::Acquire) as usize).min(3)
    }

    #[inline]
    pub(crate) fn record_first_object_cand(&self) {
        self.first_object_cands[self.phase_idx()]
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }

    #[inline]
    pub(crate) fn record_explicit_list_walk(&self) {
        self.explicit_list_walks[self.phase_idx()]
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }

    #[inline]
    pub(crate) fn record_list_override_hit(&self) {
        self.list_override_hits[self.phase_idx()]
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }

    #[inline]
    pub(crate) fn record_removed_list_check(&self) {
        self.removed_list_checks
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }

    pub(crate) fn reset(&self) {
        for c in &self.first_object_cands {
            c.store(0, std::sync::atomic::Ordering::Relaxed);
        }
        for c in &self.explicit_list_walks {
            c.store(0, std::sync::atomic::Ordering::Relaxed);
        }
        for c in &self.list_override_hits {
            c.store(0, std::sync::atomic::Ordering::Relaxed);
        }
        self.removed_list_checks
            .store(0, std::sync::atomic::Ordering::Relaxed);
    }

    pub(crate) fn first_object_cands(&self, phase: ListProbePhase) -> u64 {
        self.first_object_cands[phase as usize].load(std::sync::atomic::Ordering::Relaxed)
    }

    pub(crate) fn explicit_list_walks(&self, phase: ListProbePhase) -> u64 {
        self.explicit_list_walks[phase as usize].load(std::sync::atomic::Ordering::Relaxed)
    }

    pub(crate) fn list_override_hits(&self, phase: ListProbePhase) -> u64 {
        self.list_override_hits[phase as usize].load(std::sync::atomic::Ordering::Relaxed)
    }

    pub(crate) fn removed_list_checks(&self) -> u64 {
        self.removed_list_checks
            .load(std::sync::atomic::Ordering::Relaxed)
    }
}

#[cfg(test)]
#[path = "graph_tests.rs"]
mod tests;

#[cfg(test)]
mod append_unique_tests {
    use super::*;
    use sparkles_budget::{MemoryDomain, ParentRefused, Scope};
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

    /// Verifies that `append_unique_unindexed` transfers retained credit directly from
    /// pre-admitted work to `self.held` before releasing scratch (no credit dip that a
    /// concurrent parent consumer could steal), and leaves graph state untouched on
    /// pre-admission failure.
    #[test]
    fn append_unique_unindexed_transfers_credit_atomically_without_dip() {
        for count in [500usize, PAR_MIN + 40_000] {
            let cap_bytes = 64u64 << 20;
            let in_use = Arc::new(AtomicU64::new(0));
            let steal_on_release = Arc::new(AtomicBool::new(false));
            let stolen = Arc::new(AtomicBool::new(false));
            let takes_after_steal = Arc::new(AtomicU64::new(0));

            let take_in_use = in_use.clone();
            let take_stolen = stolen.clone();
            let take_after = takes_after_steal.clone();
            let give_in_use = in_use.clone();
            let give_arm = steal_on_release.clone();
            let give_stolen = stolen.clone();

            let parent = MemoryDomain::unpooled().parent(
                move |bytes| {
                    if take_stolen.load(Ordering::SeqCst) {
                        take_after.fetch_add(1, Ordering::SeqCst);
                        return Err(ParentRefused::Limit {
                            limit: cap_bytes,
                            requested: cap_bytes.saturating_add(bytes),
                            scope: Scope::Work,
                        });
                    }
                    let prev = take_in_use.fetch_add(bytes, Ordering::SeqCst);
                    if prev.saturating_add(bytes) > cap_bytes {
                        take_in_use.fetch_sub(bytes, Ordering::SeqCst);
                        return Err(ParentRefused::Limit {
                            limit: cap_bytes,
                            requested: prev.saturating_add(bytes),
                            scope: Scope::Work,
                        });
                    }
                    Ok(())
                },
                move |bytes| {
                    give_in_use.fetch_sub(bytes, Ordering::SeqCst);
                    if give_arm.load(Ordering::SeqCst) {
                        // Simulate a concurrent consumer instantly taking all released
                        // parent credit so any re-acquisition attempt must fail.
                        give_stolen.store(true, Ordering::SeqCst);
                    }
                },
            );

            let budget = Budget::with_parent(None, Some(parent));
            let mut g = Graph::try_with_capacity(0, &budget).unwrap();
            let mut out = Vec::with_capacity(count);
            for i in 0..count as u64 {
                out.push([i + 1, 7, i + 2]);
            }
            let out_held = Held::try_new(&budget, out.capacity() * size_of::<Triple>()).unwrap();

            // Arm the concurrent-steal trigger right before `append_unique_unindexed`.
            // Dropping `out_held` / `scratch_held` will trigger parent release for the
            // large batch, and no subsequent `take` may occur during commit/settle.
            steal_on_release.store(true, Ordering::SeqCst);
            let added = g
                .append_unique_unindexed(out, out_held)
                .expect("atomic credit transfer must not re-acquire after release");
            assert_eq!(added, count);
            assert_eq!(
                takes_after_steal.load(Ordering::SeqCst),
                0,
                "count={count}: append_unique_unindexed dipped and re-acquired parent credit"
            );
            assert_eq!(g.held.bytes(), g.heap_bytes());
            assert_eq!(g.len() as usize, count);
            assert_eq!(g.live(), count);
            drop(g);
            assert_eq!(budget.used(), 0);
        }

        // Pre-admission failure must leave graph state completely untouched.
        let tight = Budget::new(Some(Graph::fixed_heap_bytes() + 1024));
        let mut g = Graph::try_with_capacity(0, &tight).unwrap();
        let before_heap = g.heap_bytes();
        let out: Vec<Triple> = (0..100u64).map(|i| [i + 1, 9, i + 2]).collect();
        let out_held = Held::new(&tight);
        let err = g
            .append_unique_unindexed(out, out_held)
            .expect_err("tight budget must refuse before mutating graph");
        assert!(err.is::<crate::budget::MemoryExceeded>(), "{err:#}");
        assert_eq!(g.len(), 0);
        assert_eq!(g.live(), 0);
        assert_eq!(g.heap_bytes(), before_heap);
        assert!(g.pending.is_none());
    }
}
