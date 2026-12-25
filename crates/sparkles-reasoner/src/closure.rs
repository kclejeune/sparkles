//! Closure operators for transitive and equivalence rules (spec F23, roadmap item 485).
//!
//! A rule of the form `(?x C ?y), (?y C ?z) -> (?x C ?z)`, with an optional
//! `notEqual(?x, ?z)`, or its guarded form `(?p G O), (?x ?p ?y), (?y ?p ?z) -> (?x ?p ?z)`
//! (`prp-trp`), is not evaluated as a join. After each iteration's merge an operator
//! closes the relation instead: it condenses the strongly connected components of the
//! relation's graph, works out the reachable set of each component once, from the sinks
//! up, and emits the pairs that are not facts yet. When the program also has the
//! symmetric rule `(?x C ?y) [notEqual(?x, ?y)] -> (?y C ?x)` for the same constant
//! predicate (`eq-sym` with `eq-trans`), the operator closes the relation as an
//! equivalence with union-find, so that each class is closed in one pass.
//!
//! The rules stay in the program, so explanations and maintenance still name them, and
//! the closure is the fixpoint the rules reach: the operator only reaches it in fewer
//! iterations. A program with a rule that is not monotonic (see
//! [`crate::engine::incremental_blocker`]), or one that reads lists and builds them,
//! runs without operators, because the order of derivation matters there. A program
//! that reads lists and derives list facts through a variable predicate starts again
//! without operators when such a fact appears ([`Restart`]).
//!
//! The operator is semi-naive. It keeps, per predicate, the row up to which the relation
//! is closed. The relation of the rows before that mark needs nothing more, so with few
//! new edges the operator reads only the nodes that reach a new edge and the nodes they
//! reach, through the graph's indexes. With many new edges it reads the whole relation.
//!
//! The pairs an operator emits flow into the graph in batches of at most [`BATCH`]
//! triples (roadmap item 865): a batch is merged, and its ids given, as soon as it is
//! full, so the operator's output buffer and the merge's tables and buffers are sized to
//! a batch and not to the closure, whose pairs can outnumber the facts of the run so far.
//! Merging the batches in the order they are emitted gives every pair the id one merge
//! of all of them would have given it.
//!
//! `notEqual` compares literal values, so a filter of reflexive pairs differs from a
//! comparison of ids when two literals with distinct ids and equal values meet in one
//! relation. The operator then gives the rule back to the ordinary evaluator for the rest
//! of the run, with one full evaluation, so the result stays the rules' fixpoint.

use crate::budget::{Budget, BudgetFailure, Held, table_bytes, table_capacity, table_grown};
use crate::builtins::{BuiltinKind, same_value};
use crate::engine::{Atom, CHead, CRule, Slot, incremental_blocker, reads_lists};
use crate::facts::{Base, Memo};
use crate::graph::{Graph, Triple};
use crate::terms::{Kind, Terms};
use oxrdf::Term;
use oxrdf::vocab::rdf;
use rustc_hash::{FxHashMap, FxHashSet};
use sparkles_core::index::{BLOCK_ROWS, Perm};
use sparkles_core::store::Chunk;
use std::mem::size_of;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

/// Inner steps between two polls of the cancellation flag.
const POLL_EVERY: usize = 32;

/// Counts inner steps and polls the cancellation flag every [`POLL_EVERY`] of them.
struct Poll<'a> {
    cancel: Option<&'a AtomicBool>,
    steps: usize,
}

impl<'a> Poll<'a> {
    fn new(cancel: Option<&'a AtomicBool>) -> Poll<'a> {
        // Observe an already cancelled run even on a tiny relation.
        Poll {
            cancel,
            steps: POLL_EVERY - 1,
        }
    }

    #[inline]
    fn tick(&mut self, k: usize) -> anyhow::Result<()> {
        let Some(cancel) = self.cancel else {
            return Ok(());
        };
        self.steps += k;
        if self.steps >= POLL_EVERY {
            self.steps = 0;
            if cancel.load(Ordering::Relaxed) {
                anyhow::bail!("reasoning cancelled");
            }
        }
        Ok(())
    }

    /// Meter before the base tier filters excluded graphs or duplicate quads.
    fn scan_base(
        &mut self,
        base: &Base,
        predicate: u64,
        object: Option<u64>,
        visit: impl FnMut(Triple) -> bool,
    ) -> anyhow::Result<()> {
        if self.cancel.is_none() {
            base.for_each(None, Some(predicate), object, visit)?;
        } else {
            let mut memo = Memo::default();
            let done = base.for_each_with_poll(
                &mut memo,
                None,
                Some(predicate),
                object,
                || self.tick(1),
                visit,
            );
            base.add_scans(memo.scans);
            done?;
        }
        Ok(())
    }

    /// Stream one graph in PSO order without pinning a memo of expanded
    /// blocks beside the adjacency. The store checks between blocks and
    /// during delta merges. The visitor meters even rejected rows.
    fn scan_blocks(
        &mut self,
        base: &Base,
        q: u64,
        graph: u64,
        mut visit: impl FnMut(Triple) -> bool,
    ) -> anyhow::Result<()> {
        let cancel = self.cancel;
        let check = || {
            if cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
                return Err(sparkles_core::Error::Cancelled);
            }
            Ok(())
        };
        base.add_scans(1);
        let scanned = base.snap.scan_checked(Perm::Pso, &[q], check, |chunk| {
            let mut row = |[p, s, o, g]: [u64; 4]| {
                self.tick(1).map_err(|_| sparkles_core::Error::Cancelled)?;
                Ok(g != graph || visit([s, p, o]))
            };
            match chunk {
                Chunk::Block(block, start, end) => {
                    for i in start..end {
                        if !row(block.key(i))? {
                            return Ok(false);
                        }
                    }
                    Ok(true)
                }
                Chunk::Row(key) => row(key),
            }
        });
        if matches!(scanned, Err(sparkles_core::Error::Cancelled)) {
            anyhow::bail!("reasoning cancelled");
        }
        Ok(scanned?)
    }
}

/// Pairs of a closure per merge into the graph, unless [`set_batch`] chose another size.
const BATCH: usize = 1 << 22;

/// The batch size a test or a measurement chose, or zero for [`BATCH`].
static CHOSEN_BATCH: AtomicUsize = AtomicUsize::new(0);

/// Merge the operators' pairs into the graph every `n` pairs, or every [`BATCH`] with
/// zero. For tests and measurements; it applies to every run of the process.
#[cfg(any(test, feature = "bench-internals"))]
#[doc(hidden)]
pub fn set_batch(n: usize) {
    CHOSEN_BATCH.store(n, Ordering::Relaxed);
}

fn batch() -> usize {
    match CHOSEN_BATCH.load(Ordering::Relaxed) {
        0 => BATCH,
        n => n,
    }
}

/// An operator's pairs passed the room left for an iteration's candidates.
#[derive(Debug)]
struct Overflow;

impl std::fmt::Display for Overflow {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("closure candidates over the limit")
    }
}

impl std::error::Error for Overflow {}

/// Where an operator's pairs go: a buffer of at most [`batch`] pairs, charged as it grows
/// and merged into the graph's columns and triple index when it is full, which
/// deduplicates the next batch against it. The predicate's new facts enter its orders
/// once, when [`finish`](Self::finish) ends the predicate, as one merge of the whole
/// closure would have added them. The sink holds the graph while it lives, so no probe
/// reads the facts before they are indexed. `room` bounds the pairs of the operator's
/// step over its predicates, as `max_out` bounds the candidates of an iteration, and the
/// check comes before a pair is buffered, so a step that passes the room has merged
/// nothing of its last batch.
struct Sink<'g> {
    g: &'g mut Graph,
    out: Vec<Triple>,
    /// the charge of `out`
    held: Held,
    /// pairs emitted so far in the operator's step, the buffered ones included
    total: usize,
    room: usize,
    batch: usize,
    /// every triple emitted to this sink is guaranteed distinct and absent from both base
    /// and derived tiers, so flushes can take `Graph::append_unique_unindexed`
    disjoint: bool,
    /// merges done, for the log
    merges: usize,
    /// stops the sort of the merged pairs
    cancel: Option<&'g AtomicBool>,
}

impl<'g> Sink<'g> {
    fn new(g: &'g mut Graph, budget: &Arc<Budget>, total: usize, room: usize) -> Sink<'g> {
        let disjoint = !g.has_equiv();
        Sink {
            held: Held::new(budget),
            g,
            out: Vec::new(),
            total,
            room,
            batch: batch(),
            disjoint,
            merges: 0,
            cancel: None,
        }
    }

    fn budget(&self) -> &Arc<Budget> {
        self.held.budget()
    }

    /// Buffer a pair, charging each growth of the buffer before it is reserved, and merge
    /// the buffer once it holds a batch.
    #[inline]
    fn emit(&mut self, t: Triple) -> anyhow::Result<()> {
        if self.total >= self.room {
            return Err(Overflow.into());
        }
        if self.out.len() == self.out.capacity() {
            // at most a batch, and at most what the room still allows; the new buffer is
            // charged beside the old one, which a moving growth copies from
            let left = self.room - self.total + self.out.len();
            let before = self.out.capacity();
            let cap = (before * 2).max(1024).min(self.batch).min(left);
            self.held.try_grow(cap * size_of::<Triple>())?;
            self.out.reserve_exact(cap - self.out.len());
            if self.out.capacity() > cap {
                self.held
                    .try_grow((self.out.capacity() - cap) * size_of::<Triple>())?;
            }
            self.held.shrink(before * size_of::<Triple>());
        }
        self.out.push(t);
        self.total += 1;
        if self.out.len() >= self.batch {
            self.flush()?;
        }
        Ok(())
    }

    /// Append consecutive missing targets in bounded chunks. Only write
    /// directly into already charged spare capacity. Leave every growth,
    /// batch boundary and room failure to the ordinary single-pair path.
    fn emit_run(
        &mut self,
        ids: &[u64],
        pair: impl Fn(u64) -> Triple,
        poll: &mut Poll,
    ) -> anyhow::Result<()> {
        poll.tick(POLL_EVERY)?;
        for chunk in ids.chunks(POLL_EVERY) {
            let n = chunk.len();
            if n <= self.out.capacity() - self.out.len()
                && n < self.batch - self.out.len()
                && n <= self.room - self.total
            {
                self.out.extend(chunk.iter().copied().map(&pair));
                self.total += n;
            } else {
                for &b in chunk {
                    self.emit(pair(b))?;
                }
            }
            poll.tick(POLL_EVERY)?;
        }
        Ok(())
    }

    /// Merge the buffered pairs and index the predicate's new facts.
    fn finish(mut self) -> anyhow::Result<usize> {
        self.flush()?;
        self.index()?;
        Ok(self.total)
    }

    /// Drop the buffered pairs, which are not merged, and index what was merged, which
    /// is nothing when the operator gives its rules back, since it decides that before it
    /// emits a pair.
    fn discard(mut self) -> anyhow::Result<()> {
        self.out = Vec::new();
        self.held = Held::new(self.budget());
        self.index()
    }

    fn index(&mut self) -> anyhow::Result<()> {
        let cancel = self.cancel;
        self.g
            .index_pending_controlled(&|| cancel.is_some_and(|c| c.load(Ordering::Relaxed)))?;
        Ok(())
    }

    /// Merge the buffered pairs. The buffer's charge goes with it and is released when the
    /// merge has copied the new facts into the tier.
    fn flush(&mut self) -> anyhow::Result<()> {
        if self.out.is_empty() {
            return Ok(());
        }
        let out = std::mem::take(&mut self.out);
        let fresh = Held::new(self.budget());
        let held = std::mem::replace(&mut self.held, fresh);
        tracing::debug!(
            outputs = out.len(),
            merges = self.merges,
            used_bytes = held.budget().used(),
            peak_bytes = held.budget().peak(),
            tier_bytes = self.g.heap_bytes(),
            "closure operator outputs before their merge"
        );
        if self.disjoint {
            self.g.append_unique_unindexed(out, held)?;
        } else {
            self.g.merge_unindexed(out, held)?;
        }
        self.merges += 1;
        Ok(())
    }
}

/// Make room in `map` for one more entry. A growth charges the new table to `held` before
/// it is reserved, beside the old one that the move reads from, and gives the old one's
/// charge back after it.
fn reserve_one<V>(map: &mut FxHashMap<u64, V>, held: &mut Held) -> Result<(), BudgetFailure> {
    if map.len() == map.capacity() {
        let bytes = |cap: usize| table_bytes(cap, size_of::<(u64, V)>());
        let before = map.capacity();
        let want = (before * 2).max(16);
        held.try_grow(bytes(want))?;
        map.reserve(want - map.len());
        if map.capacity() > want {
            held.try_grow(bytes(map.capacity()) - bytes(want))?;
        }
        held.shrink(bytes(before));
    }
    Ok(())
}

/// Make room in `map` for key `k` if absent, charging table growth before reservation.
/// Only for insert-only maps (where `map.capacity()` matches the live bucket allocation).
fn reserve_map_one<K: Eq + std::hash::Hash, V>(
    map: &mut FxHashMap<K, V>,
    k: &K,
    held: &mut Held,
) -> Result<(), BudgetFailure> {
    if map.contains_key(k) {
        return Ok(());
    }
    if map.len() == map.capacity() {
        let bytes = |cap: usize| table_bytes(cap, size_of::<(K, V)>());
        let before = map.capacity();
        let want = (before * 2).max(16);
        held.try_grow(bytes(want))?;
        map.reserve(want - map.len());
        if map.capacity() > want {
            held.try_grow(bytes(map.capacity()) - bytes(want))?;
        }
        held.shrink(bytes(before));
    }
    Ok(())
}

/// Make room in `map` for key `k` if absent, rebuilding into a freshly charged table when
/// `map.len() == map.capacity()` (including after tombstone-producing removals where
/// `HashMap::capacity()` is lower than the allocated bucket table). `held` must track `map`
/// exclusively so `held.bytes()` records the exact live bucket allocation.
fn reserve_map_rehash<K: Eq + std::hash::Hash, V>(
    map: &mut FxHashMap<K, V>,
    k: &K,
    held: &mut Held,
) -> Result<(), BudgetFailure> {
    if map.contains_key(k) {
        return Ok(());
    }
    if map.len() == map.capacity() {
        let elem = size_of::<(K, V)>();
        let old_bytes = held.bytes();
        let want_items = map.len().saturating_mul(2).max(14);
        let new_cap = table_capacity(want_items);
        let new_bytes = table_bytes(new_cap, elem);
        held.try_grow(new_bytes)?;
        let mut next: FxHashMap<K, V> =
            FxHashMap::with_capacity_and_hasher(new_cap, Default::default());
        let actual_bytes = table_bytes(next.capacity(), elem);
        if actual_bytes > new_bytes
            && let Err(e) = held.try_grow(actual_bytes - new_bytes)
        {
            drop(next);
            held.shrink(new_bytes);
            return Err(e);
        }
        next.extend(map.drain());
        let old = std::mem::replace(map, next);
        drop(old);
        let kept = old_bytes + actual_bytes.max(new_bytes);
        held.shrink(kept - actual_bytes);
    }
    Ok(())
}

/// Insert `x` into `set`, charging table growth before reservation.
fn insert_set_one<T: Eq + std::hash::Hash>(
    set: &mut FxHashSet<T>,
    x: T,
    held: &mut Held,
) -> Result<bool, BudgetFailure> {
    if set.contains(&x) {
        return Ok(false);
    }
    if set.len() == set.capacity() {
        let bytes = |cap: usize| table_bytes(cap, size_of::<T>());
        let before = set.capacity();
        let want = (before * 2).max(16);
        held.try_grow(bytes(want))?;
        set.reserve(want - set.len());
        if set.capacity() > want {
            held.try_grow(bytes(set.capacity()) - bytes(want))?;
        }
        held.shrink(bytes(before));
    }
    Ok(set.insert(x))
}

/// Push `x` onto `v`, charging a growth of its buffer as [`reserve_one`] charges a table.
fn push_moved<T>(v: &mut Vec<T>, x: T, held: &mut Held) -> Result<(), BudgetFailure> {
    if v.len() == v.capacity() {
        let before = v.capacity();
        let want = (before * 2).max(4);
        held.try_grow(want * size_of::<T>())?;
        v.reserve_exact(want - v.len());
        if v.capacity() > want {
            held.try_grow((v.capacity() - want) * size_of::<T>())?;
        }
        held.shrink(before * size_of::<T>());
    }
    v.push(x);
    Ok(())
}

/// The predicates an operator closes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Over {
    /// one constant predicate
    Fixed(u64),
    /// every `?p` with a fact `(?p G O)`, for `(G, O)`
    Guarded(u64, u64),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Shape {
    /// transitive closure by strongly connected components
    Transitive,
    /// symmetric and transitive closure by union-find
    Equivalence,
}

#[derive(Debug)]
struct Op {
    /// the rules the operator stands for, the transitive one first
    rules: Vec<usize>,
    over: Over,
    shape: Shape,
    /// the transitive rule filters `notEqual(?x, ?z)`
    irreflexive: bool,
    /// per predicate: the rows before this one are closed
    marks: FxHashMap<u64, u32>,
    /// given back to the ordinary evaluator
    off: bool,
    /// the charge of `marks` and of the base's cached counts of the predicates the
    /// operator has probed, which both last for the run: it only grows
    kept: Option<Held>,
    /// an adorned copy of a demand program: how its magic atom binds it
    seeded: Option<Seeded>,
    /// the atoms of an adorned copy whose terms are all constants (the guard of a
    /// `prp-trp` copy for one predicate), which must hold for it to derive anything
    conds: Vec<Triple>,
    /// in a demand program, `rdf:first` and `rdf:rest`, which the operator never closes:
    /// a guarded operator that meets either gives its rule back
    lists: Option<[u64; 2]>,
    /// optional guarded symmetric rule paired with a plain non-irreflexive guarded
    /// transitive operator (`prp-symp` with `prp-trp`): `(guard_p, guard_o, not_literal_y,
    /// sym_rule_idx)`
    guarded_sym: Option<(u64, u64, bool, usize)>,
}

/// Which way an adorned copy reads its relation from the values asked for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Dir {
    /// the magic atom binds the subject: the objects each value reaches
    Forward,
    /// the magic atom binds the object: the subjects that reach each value
    Backward,
}

/// How the magic atom of an adorned copy binds it (spec F23 Phase 2). A copy
/// `m(..), (?x P ?y), (?y P ?z) -> (?x P ?z)` whose magic atom binds `?x` derives, at its
/// fixpoint, the pairs `(x, z)` for every `x` its magic facts hold and every `z` that `x`
/// reaches, since each such pair follows from a shorter one from the same `x` and one
/// edge. The mirror holds for `?z`, and a copy that binds neither derives the whole
/// closure once its magic fact holds. The operator emits that fixpoint, so the program
/// derives the facts the joins would.
#[derive(Debug)]
struct Seeded {
    /// the magic predicate
    m: u64,
    /// positions of the magic fact (0 or 2) that hold a constant of the atom, with it
    fixed: Vec<(usize, u64)>,
    /// the position of the bound end in the magic fact, and the way it reads
    end: Option<(usize, Dir)>,
    /// the position of the predicate in the magic fact, for a guarded rule
    p_at: Option<usize>,
    /// the magic facts before this row were read in the run, or none yet
    mm: Option<u32>,
}

/// The pairs that operators of one kind merged, and the steps in which they merged any.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Counts {
    pub pairs: u64,
    pub steps: u64,
}

/// What the closure operators of a run did, by the kind of rule they stand for.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Stats {
    /// rules without a magic atom
    pub plain: Counts,
    /// adorned copies whose magic atom binds the subject
    pub forward: Counts,
    /// adorned copies whose magic atom binds the object
    pub backward: Counts,
    /// adorned copies whose magic atom binds neither end
    pub full: Counts,
    /// adorned copies of a rule with a variable predicate (`prp-trp`), of every kind
    /// above
    pub guarded: Counts,
    /// adorned copies of a rule with a constant predicate under a key whose magic facts
    /// hold the predicate (`Bound`), of every kind above
    pub bound_constant: Counts,
    /// adorned copies of a transitive rule closed with the copy of a symmetric rule as an
    /// equivalence, by union-find (item 521), which `full` counts too
    pub equivalence: Counts,
    /// graphs of a relation that operators built and closed
    pub walks: u64,
    /// of those, the ones that merged no pair
    pub idle: u64,
    /// of those, the ones that new edges since the operator last closed the relation
    /// called for, for every value asked for or for the whole relation
    pub rewalks: u64,
}

/// What one closure step did.
pub(crate) struct Stepped {
    /// new rows
    pub added: usize,
    /// rules that the ordinary evaluator takes back, each with one full evaluation next
    pub refresh: Vec<usize>,
}

/// Symmetric-closure status for one `(guarded_sym_rule_idx, predicate)` pair.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SymState {
    /// `predicate` was symmetrically and transitively closed through row `hi` by the
    /// equivalence operator, so the guarded symmetric rule may skip `predicate` through `hi`.
    Closed(u32),
    /// `predicate` carries a literal under a `notLiteral(?y)` guard and fell back to
    /// directed transitive closure. The ordinary symmetric rule handles `predicate`, and
    /// `op.marks` re-runs closure only when `predicate` gains new edges (or resets).
    DirectedFallback,
}

/// The closure operators of a program.
#[derive(Debug)]
pub(crate) struct Closures {
    ops: Vec<Op>,
    start: Option<u32>,
    /// `rdf:first` and `rdf:rest` when a rule reads lists: a derived fact of either makes
    /// what the list builtins read depend on when it appears
    lists: Option<[u64; 2]>,
    stats: Stats,
    ledger: Ledger,
    /// `(sym_rule_idx, predicate)` -> symmetric-closure certificate or directed-fallback
    /// marker, charged exclusively to `sym_closed_held`.
    sym_closed: FxHashMap<(usize, u64), SymState>,
    sym_closed_held: Option<Held>,
    /// Reusable per-iteration map from guarded symmetric rule index to predicates skipped
    /// through the current delta end, charged to `sym_skip_held`.
    sym_skip: FxHashMap<usize, FxHashSet<u64>>,
    sym_skip_held: Option<Held>,
}

/// What the run's operators know of each relation they close, which spares them walks
/// that merge nothing.
#[derive(Debug, Default)]
struct Ledger {
    /// per predicate, the row ranges of the pairs that transitive operators merged, in
    /// order: each pair is in the closure of the edges before it, so it changes what no
    /// value reaches, and edges after a mark that are all such pairs call for no walk
    merged: FxHashMap<u64, Vec<(u32, u32)>>,
    /// per predicate, the row before which a transitive operator closed the whole
    /// relation, and whether it left out the pairs `(x, x)` (a `notEqual` filter): until
    /// an edge that is not a merged pair follows it, every pair an operator over the
    /// predicate could emit is there
    closed: FxHashMap<u64, (u32, bool)>,
    /// the charge of the above, which lasts for the run
    held: Option<Held>,
}

impl Ledger {
    /// The edges of `q` in rows `[lo, now)` that are not pairs operators merged.
    fn edges(&self, g: &Graph, q: u64, lo: u32, now: u32) -> usize {
        if lo >= now {
            return 0;
        }
        let n = g.count_p(q, lo, now);
        let Some(rs) = self.merged.get(&q) else {
            return n;
        };
        let from = rs.partition_point(|r| r.1 <= lo);
        let merged: usize = rs[from..]
            .iter()
            .take_while(|r| r.0 < now)
            .map(|r| (r.1.min(now) - r.0.max(lo)) as usize)
            .sum();
        n - merged.min(n)
    }

    /// Whether the relation of `q` is closed for an operator, with or without its
    /// `notEqual` filter, at row `now`.
    fn holds(&self, g: &Graph, q: u64, irreflexive: bool, now: u32) -> bool {
        self.closed
            .get(&q)
            .is_some_and(|&(at, irr)| (irreflexive || !irr) && self.edges(g, q, at, now) == 0)
    }

    /// Record the rows `[lo, hi)` of pairs of `q` that a transitive operator merged.
    fn merge(&mut self, q: u64, lo: u32, hi: u32, budget: &Arc<Budget>) -> anyhow::Result<()> {
        if lo >= hi {
            return Ok(());
        }
        let held = self.held.get_or_insert_with(|| Held::new(budget));
        if !self.merged.contains_key(&q) {
            reserve_one(&mut self.merged, held)?;
        }
        let rs = self.merged.entry(q).or_default();
        match rs.last_mut() {
            Some(last) if last.1 == lo => last.1 = hi,
            _ => push_moved(rs, (lo, hi), held)?,
        }
        Ok(())
    }

    /// Record that a transitive operator closed the whole relation of `q` from its edges
    /// before row `at`.
    fn close(
        &mut self,
        q: u64,
        at: u32,
        irreflexive: bool,
        budget: &Arc<Budget>,
    ) -> Result<(), BudgetFailure> {
        if !self.closed.contains_key(&q) {
            let held = self.held.get_or_insert_with(|| Held::new(budget));
            reserve_one(&mut self.closed, held)?;
        }
        let e = self.closed.entry(q).or_insert((at, irreflexive));
        // the later closure, and of two at one row the one with the pairs `(x, x)`, which
        // holds for an operator either way
        if at > e.0 || (at == e.0 && !irreflexive) {
            *e = (at, irreflexive);
        }
        Ok(())
    }
}

/// A run with closure operators derived list structure that rules read, so it starts
/// again without them, which gives the result of the rules' own order of derivation.
#[derive(Debug)]
pub(crate) struct Restart;

impl std::fmt::Display for Restart {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("derived list facts: the run starts again without closure operators")
    }
}

impl std::error::Error for Restart {}

#[inline]
fn var(s: Slot) -> Option<usize> {
    match s {
        Slot::Var(v) => Some(v),
        _ => None,
    }
}

/// `(?x P ?y), (?y P ?z)` in this order, with the head's `?x` and `?z`
fn chain(a: &Atom, b: &Atom, x: usize, z: usize) -> Option<usize> {
    let (s1, o1, s2, o2) = (var(a.s)?, var(a.o)?, var(b.s)?, var(b.o)?);
    (s1 == x && o2 == z && o1 == s2 && o1 != x && o1 != z).then_some(o1)
}

/// The only builtin is `notEqual(?a, ?b)` (either order): `Some(true)`; no builtin:
/// `Some(false)`; anything else: `None`.
fn filtered(r: &CRule, a: usize, b: usize) -> Option<bool> {
    match r.builtins.as_slice() {
        [] => Some(false),
        [f] if f.kind == BuiltinKind::NotEqual => {
            let args: Vec<Option<usize>> = f.args.iter().map(|s| var(*s)).collect();
            (args == [Some(a), Some(b)] || args == [Some(b), Some(a)]).then_some(true)
        }
        _ => None,
    }
}

/// A transitive rule: what it closes and whether it filters reflexive pairs.
fn transitive(r: &CRule) -> Option<(Over, bool)> {
    transitive_with(r, r.nvars)
}

/// [`transitive`] for a rule with `nvars` variables.
fn transitive_with(r: &CRule, nvars: usize) -> Option<(Over, bool)> {
    let [CHead::Triple(hs, hp, ho)] = r.head.as_slice() else {
        return None;
    };
    let (x, z) = (var(*hs)?, var(*ho)?);
    if x == z {
        return None;
    }
    let irreflexive = filtered(r, x, z)?;
    match (*hp, r.atoms.as_slice()) {
        (Slot::Const(c), [a, b]) if a.p == Slot::Const(c) && b.p == Slot::Const(c) => {
            chain(a, b, x, z).or_else(|| chain(b, a, x, z))?;
            (nvars == 3).then_some((Over::Fixed(c), irreflexive))
        }
        (Slot::Var(p), atoms) if atoms.len() == 3 => {
            let gi = atoms.iter().position(|a| {
                a.s == Slot::Var(p)
                    && matches!(a.p, Slot::Const(_))
                    && matches!(a.o, Slot::Const(_))
            })?;
            let edges: Vec<&Atom> = (0..3).filter(|&i| i != gi).map(|i| &atoms[i]).collect();
            if edges.iter().any(|a| a.p != Slot::Var(p)) {
                return None;
            }
            let y = chain(edges[0], edges[1], x, z).or_else(|| chain(edges[1], edges[0], x, z))?;
            let (Slot::Const(g), Slot::Const(o)) = (atoms[gi].p, atoms[gi].o) else {
                return None;
            };
            (nvars == 4 && p != x && p != y && p != z).then_some((Over::Guarded(g, o), irreflexive))
        }
        _ => None,
    }
}

/// A symmetric rule `(?x C ?y) -> (?y C ?x)`: `C` and whether it filters `notEqual`.
fn symmetric(r: &CRule) -> Option<(u64, bool)> {
    let [CHead::Triple(hs, Slot::Const(c), ho)] = r.head.as_slice() else {
        return None;
    };
    let [a] = r.atoms.as_slice() else {
        return None;
    };
    let (x, y) = (var(a.s)?, var(a.o)?);
    if x == y || a.p != Slot::Const(*c) || var(*hs)? != y || var(*ho)? != x || r.nvars != 2 {
        return None;
    }
    Some((*c, filtered(r, x, y)?))
}

/// An adorned copy of a symmetric rule whose magic atom binds neither end,
/// `m(c1, c2), (?x C ?y) [notEqual(?x, ?y)] -> (?y C ?x)`, as the equality stage of a
/// demand program has it for `eq-sym` (roadmap item 521).
struct SeededSym {
    /// the rule's index
    rule: usize,
    /// the relation `C`
    c: u64,
    /// the magic predicate
    m: u64,
    /// the constants of the magic atom by position, sorted, as [`Seeded::fixed`] holds them
    fixed: Vec<(usize, u64)>,
}

impl SeededSym {
    fn of(rule: usize, r: &CRule, magic: &FxHashSet<u64>) -> Option<SeededSym> {
        let [CHead::Triple(hs, Slot::Const(c), ho)] = r.head.as_slice() else {
            return None;
        };
        let [a, b] = r.atoms.as_slice() else {
            return None;
        };
        let is_magic = |at: &Atom| matches!(at.p, Slot::Const(m) if magic.contains(&m));
        let (guard, edge) = match (is_magic(a), is_magic(b)) {
            (true, false) => (a, b),
            (false, true) => (b, a),
            _ => return None,
        };
        let (Slot::Const(m), Slot::Const(gs), Slot::Const(go)) = (guard.p, guard.s, guard.o) else {
            return None;
        };
        let (x, y) = (var(edge.s)?, var(edge.o)?);
        if x == y || edge.p != Slot::Const(*c) || var(*hs)? != y || var(*ho)? != x || r.nvars != 2 {
            return None;
        }
        filtered(r, x, y)?;
        Some(SeededSym {
            rule,
            c: *c,
            m,
            fixed: vec![(0, gs), (2, go)],
        })
    }

    /// Whether the copy pairs with a transitive copy of `c` under `s`'s magic atom.
    fn pairs(&self, c: u64, s: &Seeded) -> bool {
        let mut fixed = s.fixed.clone();
        fixed.sort_unstable();
        self.c == c && self.m == s.m && self.fixed == fixed
    }
}

/// Whether `r` negates a relation atom (item 839). The tails of relations of arity three
/// or more are no obstacle (item 517): the operators close triples of a constant or a
/// guarded predicate, which a relation's key never is, and a rule that reads or writes a
/// tail joins the pairs they emit as it joins any other fact. A negated atom reads the
/// facts there are when it runs, which the operators derive earlier than joins do.
fn negates_relation(r: &CRule) -> bool {
    r.builtins
        .iter()
        .any(|b| b.kind == crate::builtins::BuiltinKind::RelAbsent)
}

/// A rule whose body has one atom over a magic predicate, an adorned copy of a demand
/// program: what the copy closes, whether it filters reflexive pairs, how its magic atom
/// binds it, and its atoms whose terms are all constants. `None` when the copy is not
/// one of a transitive rule, or when its magic atom binds both ends, where the join is a
/// lookup of the pairs asked for.
fn adorned(r: &CRule, magic: &FxHashSet<u64>) -> Option<(Over, bool, Seeded, Vec<Triple>)> {
    // [`transitive_with`] closes a rule whose two edge atoms read its head's predicate, so a
    // copy without two such atoms is passed over before it is taken apart: a run detects
    // its operators again for every stage, over every copy of a large program
    let [CHead::Triple(_, hp, _)] = r.head.as_slice() else {
        return None;
    };
    if r.atoms.iter().filter(|a| a.p == *hp).count() < 2 {
        return None;
    }
    let at: Vec<usize> = (0..r.atoms.len())
        .filter(|&i| matches!(r.atoms[i].p, Slot::Const(m) if magic.contains(&m)))
        .collect();
    let [gi] = at[..] else {
        return None;
    };
    let guard = r.atoms[gi].clone();
    let mut conds: Vec<Triple> = Vec::new();
    let mut rest = r.clone_shallow();
    rest.atoms.clear();
    for (i, a) in r.atoms.iter().enumerate() {
        if i == gi {
            continue;
        }
        match (a.s, a.p, a.o) {
            (Slot::Const(s), Slot::Const(p), Slot::Const(o)) => conds.push([s, p, o]),
            _ => rest.atoms.push(a.clone()),
        }
    }
    // the variables the rule uses without its magic atom, which must hold the atom's
    let mut used: FxHashSet<usize> = FxHashSet::default();
    let slots = rest
        .atoms
        .iter()
        .flat_map(|a| [a.s, a.p, a.o])
        .chain(rest.builtins.iter().flat_map(|b| b.args.iter().copied()))
        .chain(rest.head.iter().flat_map(|h| match h {
            CHead::Triple(s, p, o) => vec![*s, *p, *o],
            CHead::Action(_, args) => args.clone(),
        }));
    for s in slots {
        if let Slot::Var(v) = s {
            used.insert(v);
        }
    }
    let (over, irreflexive) = transitive_with(&rest, used.len())?;
    // a guarded rule's guard is an atom with variables, which a copy keeps
    if matches!(over, Over::Guarded(..)) && !conds.is_empty() {
        return None;
    }
    let [CHead::Triple(hs, hp, ho)] = rest.head.as_slice() else {
        return None;
    };
    let (x, z, p) = (var(*hs)?, var(*ho)?, var(*hp));
    let mut seeded = Seeded {
        m: match guard.p {
            Slot::Const(m) => m,
            _ => return None,
        },
        fixed: Vec::new(),
        end: None,
        p_at: None,
        mm: None,
    };
    let (mut xs, mut zs) = (None, None);
    for (pos, s) in [(0usize, guard.s), (2, guard.o)] {
        match s {
            Slot::Const(c) => seeded.fixed.push((pos, c)),
            Slot::Var(v) if v == x => xs = Some(pos),
            Slot::Var(v) if v == z => zs = Some(pos),
            Slot::Var(v) if Some(v) == p => seeded.p_at = Some(pos),
            _ => return None,
        }
    }
    seeded.end = match (xs, zs) {
        (Some(_), Some(_)) => return None,
        (Some(pos), None) => Some((pos, Dir::Forward)),
        (None, Some(pos)) => Some((pos, Dir::Backward)),
        (None, None) => None,
    };
    if seeded.p_at.is_some() && !matches!(over, Over::Guarded(..)) {
        return None;
    }
    Some((over, irreflexive, seeded, conds))
}

/// Whether `r` is a rule of a demand program that derives magic facts alone, whose
/// heads hold magic predicates and blank nodes local to the run.
fn magic_rule(r: &CRule, magic: &FxHashSet<u64>) -> bool {
    !r.head.is_empty()
        && r.head
            .iter()
            .all(|h| matches!(h, CHead::Triple(_, Slot::Const(p), _) if magic.contains(p)))
}

impl Closures {
    /// Whether the rules of a program allow operators: no rule's result depends on the
    /// order of derivation, no rule negates a relation atom, and no rule both reads lists
    /// and builds them in its head.
    pub(crate) fn admits(rules: &[CRule], terms: &Terms) -> Result<bool, BudgetFailure> {
        // a negated relation atom reads the facts there are when it runs (item 839)
        if rules
            .iter()
            .any(|r| incremental_blocker(r, terms).is_some() || negates_relation(r))
        {
            return Ok(false);
        }
        // what a list builtin reads depends on when derived list facts appear, and the
        // operators derive their pairs earlier than joins do: a program that reads lists
        // and builds them in a rule head runs without operators, and one whose rules
        // derive list facts through a variable predicate starts again without them
        // (see `Restart`)
        if rules.iter().any(reads_lists) {
            let ids = [
                terms.id_for(&Term::NamedNode(rdf::FIRST.into_owned()))?,
                terms.id_for(&Term::NamedNode(rdf::REST.into_owned()))?,
            ];
            if rules.iter().any(|r| {
                r.head
                    .iter()
                    .any(|h| matches!(h, CHead::Triple(_, Slot::Const(p), _) if ids.contains(p)))
            }) {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// The operators of `rules`, or `None` when no rule has one or the program has a rule
    /// whose result depends on the order of derivation. `start` is the row before which
    /// the facts are closed under the rules, as for [`crate::engine::run`].
    ///
    /// With `magic`, the magic predicates of a demand program (spec F23 Phase 2), the
    /// rules are a stage of that program, and an adorned copy of a transitive rule gets an
    /// operator that closes the relation for the values its magic facts ask for. The
    /// caller checks the source rules with [`Closures::admits`]: a stage's copies of a
    /// rule with a variable predicate can have a constant `rdf:first` or `rdf:rest` head
    /// that the source rule does not, and its magic rules have blank node heads. The
    /// stage's other rules are checked for the order of derivation and negated relation
    /// atoms here too, and its operators never close `rdf:first` or `rdf:rest`.
    pub(crate) fn detect(
        rules: &[CRule],
        terms: &Terms,
        start: Option<u32>,
        magic: Option<&FxHashSet<u64>>,
    ) -> Result<Option<Closures>, BudgetFailure> {
        match magic {
            None => {
                if !Closures::admits(rules, terms)? {
                    return Ok(None);
                }
            }
            Some(mp) => {
                if rules.iter().any(|r| {
                    !magic_rule(r, mp)
                        && (incremental_blocker(r, terms).is_some() || negates_relation(r))
                }) {
                    return Ok(None);
                }
            }
        }
        let list_ids = [
            terms.id_for(&Term::NamedNode(rdf::FIRST.into_owned()))?,
            terms.id_for(&Term::NamedNode(rdf::REST.into_owned()))?,
        ];
        let lists = rules.iter().any(reads_lists).then_some(list_ids);
        let syms: Vec<(usize, u64)> = rules
            .iter()
            .enumerate()
            .filter_map(|(i, r)| symmetric(r).map(|(c, _)| (i, c)))
            .collect();
        let guarded_syms: Vec<(usize, u64, u64, bool)> = if magic.is_none() {
            rules
                .iter()
                .enumerate()
                .filter_map(|(i, r)| guarded_symmetric(r).map(|(gp, go, nl)| (i, gp, go, nl)))
                .collect()
        } else {
            Vec::new()
        };
        // the adorned copies of symmetric rules that bind neither end, which pair with a
        // copy of a transitive rule over the same relation and magic fact (item 521)
        let seeded_syms: Vec<SeededSym> = match magic {
            Some(mp) => rules
                .iter()
                .enumerate()
                .filter_map(|(i, r)| SeededSym::of(i, r, mp))
                .collect(),
            None => Vec::new(),
        };
        let mut ops: Vec<Op> = Vec::new();
        for (i, r) in rules.iter().enumerate() {
            let found = match magic {
                Some(mp)
                    if r.atoms
                        .iter()
                        .any(|a| matches!(a.p, Slot::Const(m) if mp.contains(&m))) =>
                {
                    adorned(r, mp).map(|(o, irr, s, c)| (o, irr, Some(s), c))
                }
                _ => transitive(r).map(|(o, irr)| (o, irr, None, Vec::new())),
            };
            let Some((over, irreflexive, seeded, conds)) = found else {
                continue;
            };
            if magic.is_some() && matches!(over, Over::Fixed(c) if list_ids.contains(&c)) {
                continue;
            }
            let mut op = Op {
                rules: vec![i],
                over,
                shape: Shape::Transitive,
                irreflexive,
                marks: FxHashMap::default(),
                off: false,
                kept: None,
                seeded,
                conds,
                lists: magic.map(|_| list_ids),
                guarded_sym: None,
            };
            if op.seeded.is_none()
                && !op.irreflexive
                && matches!(over, Over::Guarded(..))
                && let Some(&(si, gp, go, nl)) = guarded_syms.first()
            {
                op.guarded_sym = Some((gp, go, nl, si));
            }
            if op.seeded.is_none()
                && let Over::Fixed(c) = over
                && let Some(&(si, _)) = syms.iter().find(|s| s.1 == c)
            {
                op.shape = Shape::Equivalence;
                op.rules.push(si);
            }
            // a copy that binds neither end, beside the copy of a symmetric rule under the
            // same magic fact, closes each class with union-find in one pass: the two
            // copies derive the relation's symmetric and transitive closure once the fact
            // holds, as the rules without magic atoms do
            if let (Some(s), Over::Fixed(c)) = (&op.seeded, over)
                && s.end.is_none()
                && s.p_at.is_none()
                && op.conds.is_empty()
                && let Some(sym) = seeded_syms.iter().find(|sym| sym.pairs(c, s))
            {
                op.shape = Shape::Equivalence;
                op.rules.push(sym.rule);
            }
            ops.push(op);
        }
        // a symmetric rule that two equivalence operators share stays with the first
        let mut taken = FxHashSet::default();
        for op in &mut ops {
            op.rules.retain(|&r| taken.insert(r));
        }
        ops.retain(|op| !op.rules.is_empty());
        Ok((!ops.is_empty()).then_some(Closures {
            ops,
            start,
            lists,
            stats: Stats::default(),
            ledger: Ledger::default(),
            sym_closed: FxHashMap::default(),
            sym_closed_held: None,
            sym_skip: FxHashMap::default(),
            sym_skip_held: None,
        }))
    }

    /// Refresh and return the reusable, budget-charged map from rule index to predicates
    /// skipped through row `de` by paired symmetric+transitive equivalence closure or owned
    /// by compact symmetric+transitive predicate components.
    pub(crate) fn refresh_sym_skip(
        &mut self,
        de: u32,
        components: Option<&crate::predicate_components::PredicateComponents>,
        budget: &Arc<Budget>,
    ) -> Result<&FxHashMap<usize, FxHashSet<u64>>, BudgetFailure> {
        for set in self.sym_skip.values_mut() {
            set.clear();
        }
        let has_comps = components.is_some_and(|c| !c.is_empty());
        if self.sym_closed.is_empty() && !has_comps {
            return Ok(&self.sym_skip);
        }
        let held = self.sym_skip_held.get_or_insert_with(|| Held::new(budget));
        for (&(ri, q), &state) in &self.sym_closed {
            if let SymState::Closed(hi) = state
                && hi >= de
            {
                reserve_map_one(&mut self.sym_skip, &ri, held)?;
                let set = self.sym_skip.entry(ri).or_default();
                insert_set_one(set, q, held)?;
            }
        }
        if let Some(comps) = components
            && !comps.is_empty()
        {
            let (admitted, _admitted_held) = comps.try_admitted_predicates(budget)?;
            for &ri in comps.skip_rules() {
                reserve_map_one(&mut self.sym_skip, &ri, held)?;
                let set = self.sym_skip.entry(ri).or_default();
                for &q in &admitted {
                    insert_set_one(set, q, held)?;
                }
            }
        }
        Ok(&self.sym_skip)
    }

    /// Whether rule `ri` is evaluated by an operator now.
    pub(crate) fn replaces(&self, ri: usize) -> bool {
        self.ops.iter().any(|op| !op.off && op.rules.contains(&ri))
    }

    /// Force every operator covering any predicate in `preds` to re-close that predicate
    /// from row 0 in the next step, even when no new edges arrive after `start`. Used by
    /// incremental saturation after a deletion removed facts from an operator relation.
    pub(crate) fn reset_predicates(&mut self, preds: &FxHashSet<u64>) {
        for op in &mut self.ops {
            if op.off {
                continue;
            }
            for &q in preds {
                let covers = match op.over {
                    Over::Fixed(c) => c == q,
                    Over::Guarded(..) => true,
                };
                if covers {
                    op.marks.insert(q, 0);
                }
            }
        }
        self.sym_closed.retain(|&(_, q), _| !preds.contains(&q));
    }

    /// Disable any closure operator whose rules are handled by `owl:sameAs` Union-Find
    /// canonical compression.
    pub(crate) fn disable_replaced(&mut self, replaced: &FxHashSet<usize>) {
        for op in &mut self.ops {
            if op.rules.iter().any(|r| replaced.contains(r)) {
                op.off = true;
            }
        }
    }

    /// What the operators did so far.
    pub(crate) fn stats(&self) -> Stats {
        self.stats
    }

    /// The operators' names, for the log.
    pub(crate) fn describe(&self, rules: &[CRule]) -> Vec<String> {
        self.ops
            .iter()
            .map(|op| {
                let names: Vec<&str> = op.rules.iter().map(|&r| rules[r].name.as_str()).collect();
                let mode = match &op.seeded {
                    None => "",
                    Some(s) => match s.end {
                        Some((_, Dir::Forward)) => " forward",
                        Some((_, Dir::Backward)) => " backward",
                        None => " full",
                    },
                };
                format!("{:?}{mode} {}", op.shape, names.join("+"))
            })
            .collect()
    }

    /// Close every relation with new edges since its mark, and merge the new pairs into
    /// `g`, one operator at a time. `max_out` bounds the candidates of one operator, as
    /// it bounds those of an iteration.
    pub(crate) fn step(
        &mut self,
        g: &mut Graph,
        terms: &Terms,
        budget: &Arc<Budget>,
        cancel: Option<&AtomicBool>,
        (max_out, limit): (usize, usize),
        rules: &[CRule],
    ) -> anyhow::Result<Stepped> {
        let mut stepped = Stepped {
            added: 0,
            refresh: Vec::new(),
        };
        self.check_lists(g)?;
        let start = self.start;
        let mut poll = Poll::new(cancel);
        let mut ops_ms = 0f64;
        for op in &mut self.ops {
            if op.off {
                continue;
            }
            let t_op = std::time::Instant::now();
            let (mut walks, mut idle, mut rewalks, mut edges, mut nsrc) =
                (0u64, 0u64, 0u64, 0usize, 0usize);
            let now = g.len();
            // the magic facts of an adorned copy, kept while they are read
            let seeds = match &op.seeded {
                Some(s) => {
                    let f = s.facts(g, now, budget, &mut poll)?;
                    if f.rows.is_empty() {
                        continue;
                    }
                    Some(f)
                }
                None => None,
            };
            // the predicates and their charge, kept while they are read
            let requested = seeds
                .as_ref()
                .filter(|_| op.seeded.as_ref().is_some_and(|s| s.p_at.is_some()));
            let (preds, _preds_held) = op.predicates(g, now, requested, budget, &mut poll)?;
            let prep_ms = t_op.elapsed().as_secs_f64() * 1e3;
            let npreds = preds.len();
            // the marks the operator keeps and the base's cached count of each predicate
            let kept = op.kept.get_or_insert_with(|| Held::new(budget));
            let want = table_bytes(
                op.marks.capacity().max(preds.len()),
                size_of::<(u64, u32)>(),
            ) + table_bytes(preds.len(), size_of::<(u64, u64)>());
            if want > kept.bytes() {
                kept.try_set(want)?;
            }
            let before = g.len();
            let mut done_held = Held::new(budget);
            let mut done: Vec<u64> = Vec::new();
            let mut sym_done: Vec<(usize, u64, bool)> = Vec::new();
            let mut total = 0usize;
            // in a demand program an operator never closes `rdf:first` or `rdf:rest`: a
            // guarded one whose guard admits either gives its rule back, so that joins
            // derive their facts, before it merges a pair
            let mut back = op
                .lists
                .is_some_and(|ids| preds.iter().any(|q| ids.contains(q)));
            // a guarded operator with a `notEqual` filter gives its rules back when any of
            // its predicates has a literal subject, before it merges a pair of any of
            // them, as it did when it held every pair until the step was done
            if op.irreflexive && matches!(op.over, Over::Guarded(..)) {
                for &q in &preds {
                    poll.tick(1)?;
                    let Some((local, _)) = op.local(
                        g,
                        q,
                        now,
                        start,
                        seeds.as_ref(),
                        &self.ledger,
                        budget,
                        cancel,
                        op.shape,
                        false,
                    )?
                    else {
                        continue;
                    };
                    if local.literal_subject(terms) {
                        back = true;
                        break;
                    }
                }
            }
            for q in preds {
                if back {
                    break;
                }
                poll.tick(1)?;
                if matches!(op.over, Over::Guarded(..))
                    && g.components().is_some_and(|c| c.owns_predicate(q))
                {
                    continue;
                }
                let sym_match = match op.guarded_sym {
                    Some((sgp, sgo, not_lit_y, sym_ri)) => {
                        let mut memo = Memo::default();
                        g.try_holds_before(&mut memo, &[q, sgp, sgo], now)?
                            .then_some((not_lit_y, sym_ri))
                    }
                    None => None,
                };
                let prev_sym =
                    sym_match.and_then(|(_, sym_ri)| self.sym_closed.get(&(sym_ri, q)).copied());
                let (build_shape, force_full, allow_equiv) = match (sym_match, prev_sym) {
                    (Some(_), None) => (Shape::Equivalence, true, true),
                    (Some(_), Some(SymState::Closed(_))) => (Shape::Equivalence, false, true),
                    (Some(_), Some(SymState::DirectedFallback)) | (None, _) => {
                        (op.shape, false, false)
                    }
                };
                let Some((local, again)) = op.local(
                    g,
                    q,
                    now,
                    start,
                    seeds.as_ref(),
                    &self.ledger,
                    budget,
                    cancel,
                    build_shape,
                    force_full,
                )?
                else {
                    continue;
                };
                walks += 1;
                rewalks += u64::from(again);
                edges += local.adj.len();
                nsrc += if local.emit.is_empty() {
                    local.ids.len()
                } else {
                    local.emit.iter().filter(|&&e| e).count()
                };
                let use_guarded_equiv = if allow_equiv {
                    sym_match.and_then(|(not_lit_y, sym_ri)| {
                        let safe = !not_lit_y
                            || !local.ids.iter().any(|&id| terms.kind(id) == Kind::Literal);
                        safe.then_some(sym_ri)
                    })
                } else {
                    None
                };
                let effective_shape = if use_guarded_equiv.is_some() {
                    Shape::Equivalence
                } else {
                    op.shape
                };
                let g_records = g.tier().records.is_some();
                let rows0 = g.len();
                let mut sink = Sink::new(g, budget, total, max_out);
                sink.cancel = cancel;
                let closed = match effective_shape {
                    Shape::Transitive => {
                        if op.irreflexive && local.literal_subject(terms) {
                            Ok(false)
                        } else {
                            local
                                .transitive(q, op.irreflexive, &mut sink, cancel)
                                .map(|()| true)
                        }
                    }
                    Shape::Equivalence => {
                        local.equivalence(q, op.irreflexive, terms, &mut sink, cancel)
                    }
                };
                // The path pass needs only the original adjacency, before
                // this operator added any inferred shortcuts.
                let paths = (g_records && op.seeded.is_none()).then_some(local);
                match closed {
                    Ok(true) => {}
                    Ok(false) => {
                        // nothing was merged: the check comes before the first pair
                        sink.discard()?;
                        back = true;
                        break;
                    }
                    Err(e) if e.is::<Overflow>() => {
                        return Err(crate::InferredLimitExceeded {
                            limit,
                            context: format!(
                                " (the closure of rule '{}' produced more than {max_out} candidate triples)",
                                rules[op.rules[0]].name
                            ),
                        }
                        .into());
                    }
                    Err(e) => return Err(e),
                }
                if cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
                    anyhow::bail!("reasoning cancelled");
                }
                total = sink.finish()?;
                if let Some(local) = paths
                    && g.len() > rows0
                {
                    let symmetric = use_guarded_equiv.or_else(|| op.rules.get(1).copied());
                    local.record_paths(g, q, rows0, rules, op.rules[0], symmetric, &mut poll)?;
                }
                if g.len() == rows0 {
                    idle += 1;
                }
                if let Some(sym_ri) = use_guarded_equiv {
                    push_moved(&mut sym_done, (sym_ri, q, true), &mut done_held)?;
                    self.ledger.close(q, g.len(), op.irreflexive, budget)?;
                } else {
                    if let Some((_, sym_ri)) = sym_match
                        && prev_sym != Some(SymState::DirectedFallback)
                    {
                        push_moved(&mut sym_done, (sym_ri, q, false), &mut done_held)?;
                    }
                    if op.shape == Shape::Transitive {
                        self.ledger.merge(q, rows0, g.len(), budget)?;
                        // a copy that binds no end closes the whole relation of its edges
                        if op.seeded.as_ref().is_some_and(|s| s.end.is_none()) {
                            self.ledger.close(q, now, op.irreflexive, budget)?;
                        }
                    } else if op.seeded.as_ref().is_some_and(|s| s.end.is_none()) {
                        // the classes of the whole relation are cliques now, its pairs those
                        // it emitted included, so a transitive operator over it has nothing
                        // to add until another edge arrives
                        self.ledger.close(q, g.len(), op.irreflexive, budget)?;
                    }
                }
                push_moved(&mut done, q, &mut done_held)?;
            }
            let nseeds = seeds.as_ref().map_or(0, |f| f.rows.len());
            drop(seeds);
            let after = g.len();
            self.stats.walks += walks;
            self.stats.idle += idle;
            self.stats.rewalks += rewalks;
            let op_ms = t_op.elapsed().as_secs_f64() * 1e3;
            ops_ms += op_ms;
            if op_ms >= 2.0 {
                let mode = match op.seeded.as_ref().map(|s| s.end) {
                    None => "plain",
                    Some(Some((_, Dir::Forward))) => "forward",
                    Some(Some((_, Dir::Backward))) => "backward",
                    Some(None) => "full",
                };
                tracing::debug!(
                    rule = %rules[op.rules[0]].name,
                    mode,
                    op_ms,
                    prep_ms,
                    preds = npreds,
                    walks,
                    idle,
                    rewalks,
                    edges,
                    sources = nsrc,
                    seeds = nseeds,
                    new = after - before,
                    "closure operator step"
                );
            }
            stepped.added += (after - before) as usize;
            if after > before {
                let n = (after - before) as u64;
                let counts = self.stats.of(op.seeded.as_ref());
                counts.pairs += n;
                counts.steps += 1;
                if op.seeded.is_some() && matches!(op.over, Over::Guarded(..)) {
                    self.stats.guarded.pairs += n;
                    self.stats.guarded.steps += 1;
                }
                if op.seeded.is_some() && op.shape == Shape::Equivalence {
                    self.stats.equivalence.pairs += n;
                    self.stats.equivalence.steps += 1;
                }
                if let (Some(s), Over::Fixed(c)) = (&op.seeded, op.over)
                    && s.fixed.iter().any(|&(_, v)| v == c)
                {
                    self.stats.bound_constant.pairs += n;
                    self.stats.bound_constant.steps += 1;
                }
            }
            if back {
                tracing::debug!(rule = %rules[op.rules[0]].name, "closure operator gives its rules back");
                op.off = true;
                stepped.refresh.extend(op.rules.iter().copied());
                continue;
            }
            for q in done {
                op.marks.insert(q, after);
            }
            for (sym_ri, q, closed) in sym_done {
                let state = if closed {
                    SymState::Closed(after)
                } else {
                    SymState::DirectedFallback
                };
                let sym_held = self
                    .sym_closed_held
                    .get_or_insert_with(|| Held::new(budget));
                reserve_map_rehash(&mut self.sym_closed, &(sym_ri, q), sym_held)?;
                self.sym_closed.insert((sym_ri, q), state);
            }
            drop(done_held);
            if let Some(s) = op.seeded.as_mut() {
                s.mm = Some(now);
            }
        }
        tracing::debug!(ops_ms, "closure operators' own time in the step");
        self.check_lists(g)?;
        Ok(stepped)
    }

    /// [`Restart`] when the program reads lists and the run has derived list structure
    /// (alive, non-explicit `rdf:first` or `rdf:rest` rows in the derived tier whose
    /// subject does not already have that predicate in the base tier, so `Graph::list`
    /// could read the derived row and depend on derivation order).
    fn check_lists(&self, g: &Graph) -> anyhow::Result<()> {
        if let Some([first, rest]) = self.lists {
            let (lo, hi) = (g.offset(), g.len());
            let base = g.base();
            let mut memo = Memo::default();
            for p in [first, rest] {
                if g.count_p(p, lo, hi) > 0 {
                    for r in g.cands(None, Some(p), None, lo, hi).iter() {
                        if !g.alive(r) || g.flagged(r) {
                            continue;
                        }
                        let t = g.triple(r);
                        if t[1] != p {
                            continue;
                        }
                        // If the base tier already holds `(t[0], p, _)` (for example an
                        // `owl:sameAs` object replacement on an existing `owl:AllDifferent`
                        // or `owl:oneOf` list cell), `Graph::first_object` always returns
                        // the base triple regardless of derived order.
                        if g.has_equiv()
                            && p == first
                            && let Some(b) = base
                            && b.any(&mut memo, Some(t[0]), Some(p), None)?
                        {
                            continue;
                        }
                        return Err(Restart.into());
                    }
                }
            }
        }
        Ok(())
    }
}

impl Stats {
    fn of(&mut self, seeded: Option<&Seeded>) -> &mut Counts {
        match seeded.map(|s| s.end) {
            None => &mut self.plain,
            Some(Some((_, Dir::Forward))) => &mut self.forward,
            Some(Some((_, Dir::Backward))) => &mut self.backward,
            Some(None) => &mut self.full,
        }
    }

    /// The counts of `self` and `other` together.
    pub(crate) fn add(&mut self, other: &Stats) {
        for (a, b) in [
            (&mut self.plain, other.plain),
            (&mut self.forward, other.forward),
            (&mut self.backward, other.backward),
            (&mut self.full, other.full),
            (&mut self.guarded, other.guarded),
            (&mut self.bound_constant, other.bound_constant),
            (&mut self.equivalence, other.equivalence),
        ] {
            a.pairs += b.pairs;
            a.steps += b.steps;
        }
        self.walks += other.walks;
        self.idle += other.idle;
        self.rewalks += other.rewalks;
    }
}

/// The magic facts of an adorned copy, as (row, value of the bound end, predicate),
/// sorted by predicate and row, with their charge.
struct Seeds {
    rows: Vec<(u64, u32, u64)>,
    _held: Held,
}

impl Seeds {
    /// The facts that ask for predicate `q`, or all of them when the magic atom does not
    /// hold the predicate (`by_p` false).
    fn of(&self, q: u64, by_p: bool) -> &[(u64, u32, u64)] {
        if !by_p {
            return &self.rows;
        }
        let lo = self.rows.partition_point(|r| r.0 < q);
        let hi = self.rows.partition_point(|r| r.0 <= q);
        &self.rows[lo..hi]
    }
}

impl Seeded {
    /// The magic facts among rows `< now` that the copy's magic atom matches.
    fn facts(
        &self,
        g: &Graph,
        now: u32,
        budget: &Arc<Budget>,
        poll: &mut Poll,
    ) -> anyhow::Result<Seeds> {
        let mut held = Held::new(budget);
        let mut rows: Vec<(u64, u32, u64)> = Vec::new();
        let bound = |pos| self.fixed.iter().find(|&&(i, _)| i == pos).map(|&(_, v)| v);
        let (c, spill) =
            g.try_cands_charged(bound(0), Some(self.m), bound(2), g.offset(), now, &mut held)?;
        for r in c.iter() {
            poll.tick(1)?;
            if !g.alive(r) {
                continue;
            }
            let t = g.triple(r);
            if t[1] != self.m || self.fixed.iter().any(|&(pos, v)| t[pos] != v) {
                continue;
            }
            let end = self.end.map_or(0, |(pos, _)| t[pos]);
            let q = self.p_at.map_or(0, |pos| t[pos]);
            push_moved(&mut rows, (q, r, end), &mut held)?;
        }
        drop(c);
        held.shrink(spill);
        if !rows.is_sorted() {
            rows.sort_unstable();
        }
        Ok(Seeds { rows, _held: held })
    }
}

impl Op {
    /// The predicates the operator closes now.
    fn predicates(
        &self,
        g: &Graph,
        now: u32,
        requested: Option<&Seeds>,
        budget: &Arc<Budget>,
        poll: &mut Poll,
    ) -> anyhow::Result<(Vec<u64>, Held)> {
        match self.over {
            Over::Fixed(c) => {
                let held = Held::try_new(budget, size_of::<u64>())?;
                Ok((vec![c], held))
            }
            Over::Guarded(gp, go) => {
                // charged as it grows, and returned with the vector
                let mut held = Held::new(budget);
                let mut out: Vec<u64> = Vec::new();
                // For a single bound predicate, probe the guard in each
                // tier directly. Keep the visibility and watermark of the
                // ordinary scan, even if equality owns the guard predicate.
                if let Some(seeds) = requested
                    && let Some(&(q, _, _)) = seeds.rows.first()
                    && seeds.rows.last().is_some_and(|r| r.0 == q)
                {
                    poll.tick(1)?;
                    let t = [q, gp, go];
                    let derived = g.position(&t).is_some_and(|r| r < now && g.alive(r));
                    let asserted = if !derived
                        && g.reads_base(0, now)
                        && g.base_triple_visible(&t)
                        && let Some(base) = g.base()
                    {
                        base.contains(&t)?
                    } else {
                        false
                    };
                    if derived || asserted {
                        push_moved(&mut out, q, &mut held)?;
                    }
                    return Ok((out, held));
                }
                let wanted = |q| requested.is_none_or(|f| !f.of(q, true).is_empty());
                if let Some(b) = g.base()
                    && g.reads_base(0, now)
                {
                    let mut err: Option<anyhow::Error> = None;
                    poll.scan_base(b, gp, Some(go), |t| {
                        if !g.base_triple_visible(&t) || !wanted(t[0]) {
                            return true;
                        }
                        match push_moved(&mut out, t[0], &mut held).map_err(anyhow::Error::from) {
                            Ok(()) => true,
                            Err(e) => {
                                err = Some(e);
                                false
                            }
                        }
                    })?;
                    if let Some(e) = err {
                        return Err(e);
                    }
                }
                let c = g.cands(None, Some(gp), Some(go), g.offset(), now);
                for r in c.iter() {
                    poll.tick(1)?;
                    if g.alive(r) {
                        let t = g.triple(r);
                        if t[1] == gp && t[2] == go && wanted(t[0]) {
                            push_moved(&mut out, t[0], &mut held)?;
                        }
                    }
                }
                out.sort_unstable();
                out.dedup();
                Ok((out, held))
            }
        }
    }

    /// The mark of a predicate the operator has not closed in this run: the facts
    /// before `start` are closed under the rules, the guard and the constant atoms of an
    /// adorned copy included.
    fn initial(&self, g: &Graph, q: u64, start: Option<u32>) -> anyhow::Result<u32> {
        let Some(st) = start else {
            return Ok(0);
        };
        let mut memo = Memo::default();
        for c in &self.conds {
            if !g.try_holds_before(&mut memo, c, st)? {
                return Ok(0);
            }
        }
        Ok(match self.over {
            Over::Fixed(_) => st,
            Over::Guarded(gp, go) => {
                if g.try_holds_before(&mut memo, &[q, gp, go], st)? {
                    st
                } else {
                    0
                }
            }
        })
    }

    /// The graph of predicate `q` that the operator closes in this step, or `None` when
    /// nothing changed for it. A rule without a magic atom reads the nodes that new edges
    /// since the mark change. An adorned copy reads, from the values its magic facts ask
    /// for, the nodes they reach: from every such value when the predicate has new edges
    /// since its mark or the operator meets the predicate first, and from the values of
    /// new magic facts alone otherwise. A copy whose magic atom binds no end closes the
    /// whole relation once a magic fact asks for it, from row 0 when that fact is new.
    #[allow(clippy::too_many_arguments)]
    fn local(
        &self,
        g: &Graph,
        q: u64,
        now: u32,
        start: Option<u32>,
        seeds: Option<&Seeds>,
        ledger: &Ledger,
        budget: &Arc<Budget>,
        cancel: Option<&AtomicBool>,
        shape: Shape,
        force_full: bool,
    ) -> anyhow::Result<Option<(Local, bool)>> {
        if !self.conds.is_empty() {
            let mut memo = Memo::default();
            for c in &self.conds {
                if !g.try_holds_before(&mut memo, c, now)? {
                    return Ok(None);
                }
            }
        }
        // a transitive operator has nothing to add to a relation closed as a whole
        if shape == Shape::Transitive && ledger.holds(g, q, self.irreflexive, now) {
            return Ok(None);
        }
        let fresh = |mark: u32| ledger.edges(g, q, mark, now) > 0;
        let (Some(s), Some(f)) = (&self.seeded, seeds) else {
            let mark = if force_full {
                0
            } else {
                match self.marks.get(&q) {
                    Some(&m) => m,
                    None => self.initial(g, q, start)?,
                }
            };
            if !fresh(mark) {
                return Ok(None);
            }
            let again = self.marks.contains_key(&q);
            return Local::build(g, q, mark, now, shape, budget, cancel).map(|l| Some((l, again)));
        };
        let mine = f.of(q, s.p_at.is_some());
        if mine.is_empty() {
            return Ok(None);
        }
        match s.end {
            None => {
                // closed before `start` only for a magic fact from before it
                let mark = match self.marks.get(&q) {
                    Some(&m) => m,
                    None if start.is_some_and(|st| mine.iter().any(|r| r.1 < st)) => {
                        self.initial(g, q, start)?
                    }
                    None => 0,
                };
                if !fresh(mark) {
                    return Ok(None);
                }
                let again = self.marks.contains_key(&q);
                Local::build(g, q, mark, now, self.shape, budget, cancel).map(|l| Some((l, again)))
            }
            Some((_, dir)) => {
                let mark = match self.marks.get(&q) {
                    Some(&m) => m,
                    None => self.initial(g, q, start)?,
                };
                let mm = s.mm.or(start).unwrap_or(0);
                let all = fresh(mark);
                let mut held = Held::new(budget);
                let mut sources: Vec<u64> = Vec::new();
                // Within a predicate, magic rows are ordered by row id.
                let first = if all {
                    0
                } else {
                    mine.partition_point(|r| r.1 < mm)
                };
                for r in &mine[first..] {
                    push_moved(&mut sources, r.2, &mut held)?;
                }
                if sources.is_empty() {
                    return Ok(None);
                }
                sources.sort_unstable();
                sources.dedup();
                let again = all && self.marks.contains_key(&q);
                Local::seeded(g, q, &sources, now, dir, budget, cancel).map(|l| Some((l, again)))
            }
        }
    }
}

/// A relation's graph over dense local node numbers: the out-edges of every node in it,
/// sorted, and which nodes emit their missing pairs.
struct Local {
    ids: Vec<u64>,
    off: Vec<u32>,
    adj: Vec<u32>,
    /// the nodes whose pairs to emit; all of them when empty
    emit: Vec<bool>,
    /// the edges are the relation's reversed: node `x`'s out-edges are the subjects of
    /// the facts whose object `x` is, and a pair `(x, z)` is the fact `(z q x)`
    reversed: bool,
    /// the charge of the above
    _held: Held,
}

/// Refuse a [`Local`] of `n` nodes or `n` edges when `n` is more than `u32::MAX`. That
/// many nodes have the numbers below `u32::MAX`, which marks no node, and that many edges
/// have offsets up to it. The base tier has no such bound of its own, so an input can
/// reach this one.
fn index_room(n: usize) -> Result<(), BudgetFailure> {
    if n <= u32::MAX as usize {
        return Ok(());
    }
    Err(BudgetFailure::capacity(format!(
        "the closure of one relation exceeds its 32-bit index: {n} nodes or edges are more \
         than u32::MAX"
    )))
}

struct Builder {
    ids: Vec<u64>,
    at: FxHashMap<u64, u32>,
    pairs: Vec<(u32, u32)>,
    held: Held,
}

impl Builder {
    fn new(budget: &Arc<Budget>) -> Builder {
        Builder {
            ids: Vec::new(),
            at: FxHashMap::default(),
            pairs: Vec::new(),
            held: Held::new(budget),
        }
    }

    fn bytes(&self) -> usize {
        self.ids.capacity() * size_of::<u64>()
            + table_bytes(self.at.capacity(), size_of::<(u64, u32)>())
            + self.pairs.capacity() * size_of::<(u32, u32)>()
    }

    fn charge(&mut self) -> Result<(), BudgetFailure> {
        let b = self.bytes();
        self.held.try_set(b)
    }

    /// Reserve room for `nodes` more nodes and one more pair, charging the growth of
    /// each buffer before it is reserved.
    fn room(&mut self, nodes: usize) -> Result<(), BudgetFailure> {
        let ids = self.ids.len() + nodes > self.ids.capacity();
        let at = self.at.len() + nodes > self.at.capacity();
        let pairs = self.pairs.len() == self.pairs.capacity();
        if !(ids || at || pairs) {
            return Ok(());
        }
        let grow = |cap: usize, need: usize| {
            if need > cap {
                (cap * 2).max(need).max(16)
            } else {
                cap
            }
        };
        let ids_cap = grow(self.ids.capacity(), self.ids.len() + nodes);
        let at_cap = grow(self.at.capacity(), self.at.len() + nodes);
        let pairs_cap = grow(self.pairs.capacity(), self.pairs.len() + 1);
        // a growing buffer keeps its old allocation while it builds the new one, so
        // both are charged until the growth is done
        let grown = |old: usize, new: usize| if new > old { old + new } else { old };
        self.held.try_set(
            grown(
                self.ids.capacity() * size_of::<u64>(),
                ids_cap * size_of::<u64>(),
            ) + grown(
                table_bytes(self.at.capacity(), size_of::<(u64, u32)>()),
                table_bytes(at_cap, size_of::<(u64, u32)>()),
            ) + grown(
                self.pairs.capacity() * size_of::<(u32, u32)>(),
                pairs_cap * size_of::<(u32, u32)>(),
            ),
        )?;
        self.ids.reserve_exact(ids_cap - self.ids.len());
        self.at.reserve(at_cap - self.at.len());
        self.pairs.reserve_exact(pairs_cap - self.pairs.len());
        self.charge()
    }

    #[inline]
    fn node(&mut self, id: u64) -> Result<(u32, bool), BudgetFailure> {
        if let Some(&n) = self.at.get(&id) {
            return Ok((n, false));
        }
        index_room(self.ids.len() + 1)?;
        self.room(1)?;
        let n = self.ids.len() as u32;
        self.ids.push(id);
        self.at.insert(id, n);
        Ok((n, true))
    }

    #[inline]
    fn edge(&mut self, s: u64, o: u64) -> Result<(), BudgetFailure> {
        let (a, _) = self.node(s)?;
        let (b, _) = self.node(o)?;
        self.room(0)?;
        self.pairs.push((a, b));
        Ok(())
    }

    /// The compressed adjacency of the pairs, sorted and without duplicates.
    fn finish(self, emit: Vec<bool>) -> Result<Local, BudgetFailure> {
        let (local, _at, _at_held) = self.finish_with_map(emit)?;
        Ok(local)
    }

    /// [`finish`](Self::finish), also returning the node-id map and its charge without
    /// cloning.
    fn finish_with_map(
        mut self,
        emit: Vec<bool>,
    ) -> Result<(Local, FxHashMap<u64, u32>, Held), BudgetFailure> {
        self.charge()?;
        let n = self.ids.len();
        let mut pairs = std::mem::take(&mut self.pairs);
        pairs.sort_unstable();
        pairs.dedup();
        index_room(pairs.len())?;
        self.held
            .try_grow((n + 1 + pairs.len()) * size_of::<u32>())?;
        let mut off = vec![0u32; n + 1];
        for &(a, _) in &pairs {
            off[a as usize + 1] += 1;
        }
        for i in 0..n {
            off[i + 1] += off[i];
        }
        let adj: Vec<u32> = pairs.iter().map(|&(_, b)| b).collect();
        drop(pairs);
        let at = std::mem::take(&mut self.at);
        let at_bytes = table_bytes(at.capacity(), size_of::<(u64, u32)>());
        let local_bytes = self.ids.capacity() * size_of::<u64>()
            + (off.capacity() + adj.capacity()) * size_of::<u32>()
            + emit.capacity();
        let mut held = self.held;
        held.try_set(local_bytes + at_bytes)?;
        let at_held = held.split(at_bytes);
        Ok((
            Local {
                ids: self.ids,
                off,
                adj,
                emit,
                reversed: false,
                _held: held,
            },
            at,
            at_held,
        ))
    }
}

/// Group local nodes in Tarjan order. Both callers admit the two arrays
/// before entry, including the end offset for the last component.
fn component_members(
    comp: &[u32],
    ncomp: usize,
    poll: &mut Poll,
) -> anyhow::Result<(Vec<u32>, Vec<u32>)> {
    // Counting sort by component. Filling backwards leaves the offsets at
    // the start of each range and preserves ascending local node order.
    let n = comp.len();
    let mut moff = vec![0u32; ncomp + 1];
    for &c in comp {
        poll.tick(1)?;
        moff[c as usize] += 1;
    }
    for i in 1..=ncomp {
        poll.tick(1)?;
        moff[i] += moff[i - 1];
    }
    let mut members = vec![0u32; n];
    for (x, &c) in comp.iter().enumerate().rev() {
        poll.tick(1)?;
        moff[c as usize] -= 1;
        members[moff[c as usize] as usize] = x as u32;
    }
    Ok((moff, members))
}

/// A single nontrivial SCC reaches every local node, including each source.
/// Only a condensation DAG needs a bitset to describe the targets.
enum Targets<'a> {
    All,
    Bits(&'a mut ReachRow),
}

/// A row of the condensation DAG, expanded to local node bits. Only the
/// accumulator is dense. Rows waiting for other predecessors keep just their
/// nonempty words, and the last reader frees them.
struct ReachRow {
    words: Vec<u64>,
    touched: Vec<u32>,
    len: usize,
}

impl ReachRow {
    fn new(n: usize, work: &mut Held) -> Result<Self, BudgetFailure> {
        let words = n.div_ceil(64);
        work.try_grow(words * (size_of::<u64>() + size_of::<u32>()))?;
        Ok(Self {
            words: vec![0; words],
            touched: Vec::with_capacity(words),
            len: 0,
        })
    }

    #[inline]
    fn union_word(&mut self, index: u32, bits: u64) {
        let word = &mut self.words[index as usize];
        if *word == 0 {
            self.touched.push(index);
        }
        self.len += (bits & !*word).count_ones() as usize;
        *word |= bits;
    }

    /// Restore the old sorted target order without sorting individual nodes.
    fn order(&mut self, poll: &mut Poll) -> anyhow::Result<()> {
        if self.touched.len() <= 64 && poll.cancel.is_none() {
            self.touched.sort_unstable();
        } else if self.touched.len() <= 64 {
            // Keep small sparse rows independent of the size of the graph,
            // including when the sort itself must be interruptible.
            for i in 1..self.touched.len() {
                for j in (1..=i).rev() {
                    poll.tick(1)?;
                    if self.touched[j - 1] <= self.touched[j] {
                        break;
                    }
                    self.touched.swap(j - 1, j);
                }
            }
        } else {
            self.touched.clear();
            for (i, &bits) in self.words.iter().enumerate() {
                poll.tick(1)?;
                if bits != 0 {
                    self.touched.push(i as u32);
                }
            }
        }
        Ok(())
    }

    fn targets(&self) -> impl Iterator<Item = u32> + '_ {
        self.touched.iter().flat_map(|&i| {
            let mut bits = self.words[i as usize];
            std::iter::from_fn(move || {
                if bits == 0 {
                    return None;
                }
                let z = i * 64 + bits.trailing_zeros();
                bits &= bits - 1;
                Some(z)
            })
        })
    }

    fn drain_into(
        &mut self,
        saved: &mut Vec<(u32, u64)>,
        keep: bool,
        work: &mut Held,
        poll: &mut Poll,
    ) -> anyhow::Result<()> {
        if keep {
            work.try_grow(self.touched.len() * size_of::<(u32, u64)>())?;
            saved.reserve_exact(self.touched.len());
        }
        for i in self.touched.drain(..) {
            poll.tick(1)?;
            let bits = std::mem::take(&mut self.words[i as usize]);
            if keep {
                saved.push((i, bits));
            }
        }
        self.len = 0;
        Ok(())
    }
}

impl Local {
    /// The graph of predicate `q`'s edges in rows `< now` that the edges from row `mark`
    /// on change: all of it when those are many, or include the base tier.
    fn build(
        g: &Graph,
        q: u64,
        mark: u32,
        now: u32,
        shape: Shape,
        budget: &Arc<Budget>,
        cancel: Option<&AtomicBool>,
    ) -> anyhow::Result<Local> {
        let total = g.count_p(q, 0, now);
        let fresh = g.count_p(q, mark, now);
        let mut poll = Poll::new(cancel);
        if mark >= g.offset()
            && fresh.saturating_mul(4) < total
            && let Some(l) = Local::around(g, q, (mark, now), shape, budget, total / 2, &mut poll)?
        {
            return Ok(l);
        }
        Local::scan(g, q, now, budget, &mut poll)
    }

    /// Every edge of `q` in rows `< now`.
    fn scan(
        g: &Graph,
        q: u64,
        now: u32,
        budget: &Arc<Budget>,
        poll: &mut Poll,
    ) -> anyhow::Result<Local> {
        let mut b = Builder::new(budget);
        if let Some(base) = g.base()
            && g.reads_base(0, now)
        {
            let mut err: Option<anyhow::Error> = None;
            let visit = |t: Triple| {
                if !g.base_triple_visible(&t) {
                    return true;
                }
                match b.edge(t[0], t[2]).map_err(anyhow::Error::from) {
                    Ok(()) => true,
                    Err(e) => {
                        err = Some(e);
                        false
                    }
                }
            };
            let blocks = base.blocks(None, Some(q), None);
            if blocks > 1
                && base.passes() == 1
                && let Some(graph) = base.iter_graph_ids().next()
            {
                // One expanded block, reader metadata and read-ahead spans
                // (including moving growth of the store's span deque).
                let scratch = blocks
                    .saturating_mul(4 * size_of::<(usize, usize)>())
                    .saturating_add(BLOCK_ROWS * size_of::<[u64; 4]>())
                    .saturating_add(4096);
                let _scratch = Held::try_new(budget, scratch)?;
                poll.scan_blocks(base, q, graph.0, visit)?;
            } else {
                poll.scan_base(base, q, None, visit)?;
            }
            if let Some(e) = err {
                return Err(e);
            }
        }
        let c = g.cands(None, Some(q), None, g.offset(), now);
        for r in c.iter() {
            poll.tick(1)?;
            if !g.alive(r) {
                continue;
            }
            let t = g.triple(r);
            if t[1] == q {
                b.edge(t[0], t[2])?;
            }
        }
        Ok(b.finish(Vec::new())?)
    }

    /// The nodes the new edges of rows `[mark, now)` change, and every node they reach,
    /// read through the indexes; `None` when that passes `limit` edges.
    fn around(
        g: &Graph,
        q: u64,
        (mark, now): (u32, u32),
        shape: Shape,
        budget: &Arc<Budget>,
        limit: usize,
        poll: &mut Poll,
    ) -> anyhow::Result<Option<Local>> {
        let mut memo = Memo::default();
        let mut b = Builder::new(budget);
        // the search's own sets and queues, each growth charged before it is reserved
        let mut search = Held::new(budget);
        let c = g.cands(None, Some(q), None, mark.max(g.offset()), now);
        let per = if shape == Shape::Equivalence { 2 } else { 1 };
        search.try_grow(c.len() * per * size_of::<u64>())?;
        let mut seeds: Vec<u64> = Vec::with_capacity(c.len() * per);
        for r in c.iter() {
            poll.tick(1)?;
            if g.alive(r) {
                let t = g.triple(r);
                if t[1] == q {
                    seeds.push(t[0]);
                    if shape == Shape::Equivalence {
                        seeds.push(t[2]);
                    }
                }
            }
        }
        seeds.sort_unstable();
        seeds.dedup();
        let result = (|| -> anyhow::Result<Option<Local>> {
            // the sources whose pairs change: those that reach a new edge (or, for an
            // equivalence, the classes of its ends)
            let mut sources: FxHashSet<u64> = FxHashSet::default();
            let mut queue: Vec<u64> = Vec::new();
            for &s in &seeds {
                if insert_set_one(&mut sources, s, &mut search)? {
                    push_moved(&mut queue, s, &mut search)?;
                }
            }
            let mut steps = 0usize;
            while let Some(x) = queue.pop() {
                let mut visit = |p: u64| -> anyhow::Result<bool> {
                    steps += 1;
                    if steps > limit {
                        return Ok(false);
                    }
                    poll.tick(1)?;
                    if insert_set_one(&mut sources, p, &mut search)? {
                        push_moved(&mut queue, p, &mut search)?;
                    }
                    Ok(true)
                };
                g.each_subject(&mut memo, q, x, now, &mut visit)?;
                if shape == Shape::Equivalence {
                    g.each_object(&mut memo, x, q, now, &mut visit)?;
                }
                if steps > limit {
                    return Ok(None);
                }
            }
            // every node the sources reach, with its out-edges
            let mut seen: FxHashSet<u64> = FxHashSet::default();
            let mut order: Vec<u64> = Vec::new();
            for &s in &sources {
                push_moved(&mut order, s, &mut search)?;
            }
            order.sort_unstable();
            for &s in &order {
                insert_set_one(&mut seen, s, &mut search)?;
                b.node(s)?;
            }
            let mut queue = order;
            let mut edges = 0usize;
            while let Some(x) = queue.pop() {
                g.each_object(&mut memo, x, q, now, |o| {
                    edges += 1;
                    if edges > limit {
                        return Ok(false);
                    }
                    poll.tick(1)?;
                    b.edge(x, o)?;
                    if insert_set_one(&mut seen, o, &mut search)? {
                        push_moved(&mut queue, o, &mut search)?;
                    }
                    Ok(true)
                })?;
                if edges > limit {
                    return Ok(None);
                }
            }
            search.try_grow(b.ids.len())?;
            let emit: Vec<bool> = b.ids.iter().map(|id| sources.contains(id)).collect();
            Ok(Some(
                std::mem::replace(&mut b, Builder::new(budget)).finish(emit)?,
            ))
        })();
        if let Some(base) = g.base() {
            base.add_scans(memo.scans);
        }
        result
    }

    /// The nodes that `sources` reach through predicate `q`'s edges in rows `< now`,
    /// forward or, with the edges reversed, backward, each with all its edges, read
    /// through the indexes. Only the sources emit their pairs.
    fn seeded(
        g: &Graph,
        q: u64,
        sources: &[u64],
        now: u32,
        dir: Dir,
        budget: &Arc<Budget>,
        cancel: Option<&AtomicBool>,
    ) -> anyhow::Result<Local> {
        let mut poll = Poll::new(cancel);
        let mut memo = Memo::default();
        let mut b = Builder::new(budget);
        // the search's own sets and queue, each growth charged before it is reserved
        let mut search = Held::new(budget);
        let result = (|| -> anyhow::Result<Local> {
            let mut from: FxHashSet<u64> = FxHashSet::default();
            let mut seen: FxHashSet<u64> = FxHashSet::default();
            let mut queue: Vec<u64> = Vec::new();
            for &s in sources {
                poll.tick(1)?;
                insert_set_one(&mut from, s, &mut search)?;
                if insert_set_one(&mut seen, s, &mut search)? {
                    b.node(s)?;
                    push_moved(&mut queue, s, &mut search)?;
                }
            }
            while let Some(x) = queue.pop() {
                let visit = |y: u64| -> anyhow::Result<bool> {
                    poll.tick(1)?;
                    b.edge(x, y)?;
                    if insert_set_one(&mut seen, y, &mut search)? {
                        push_moved(&mut queue, y, &mut search)?;
                    }
                    Ok(true)
                };
                match dir {
                    Dir::Forward => g.each_object(&mut memo, x, q, now, visit)?,
                    Dir::Backward => g.each_subject(&mut memo, q, x, now, visit)?,
                }
            }
            search.try_grow(b.ids.len())?;
            let emit: Vec<bool> = b.ids.iter().map(|id| from.contains(id)).collect();
            let mut l = std::mem::replace(&mut b, Builder::new(budget)).finish(emit)?;
            l.reversed = dir == Dir::Backward;
            Ok(l)
        })();
        if let Some(base) = g.base() {
            base.add_scans(memo.scans);
        }
        result
    }

    #[inline]
    fn out(&self, x: u32) -> &[u32] {
        &self.adj[self.off[x as usize] as usize..self.off[x as usize + 1] as usize]
    }

    #[inline]
    fn emits(&self, x: u32) -> bool {
        self.emit.is_empty() || self.emit[x as usize]
    }

    /// Whether a literal has an out-edge, so that a `notEqual` of values may differ from
    /// a comparison of ids.
    fn literal_subject(&self, terms: &Terms) -> bool {
        if self.reversed {
            // a subject of the relation is the end of a reversed edge
            return self
                .adj
                .iter()
                .any(|&y| terms.kind(self.ids[y as usize]) == Kind::Literal);
        }
        (0..self.ids.len())
            .any(|x| self.off[x] < self.off[x + 1] && terms.kind(self.ids[x]) == Kind::Literal)
    }

    /// A full component with uniform out-degree has fixed-width gaps
    /// per source. Fill disjoint row slices in the exact serial order.
    /// Only take a complete batch that fits before the next flush. The
    /// ordinary emitter handles all other frontiers and budget refusals.
    fn parallel_gaps(
        &self,
        q: u64,
        mine: &[u32],
        missing: usize,
        sink: &mut Sink<'_>,
        cancel: Option<&AtomicBool>,
    ) -> anyhow::Result<bool> {
        use rayon::prelude::*;
        if missing < 65536
            || !self.emit.is_empty()
            || mine.len() < 2
            || missing >= sink.batch - sink.out.len()
            || rayon::current_num_threads() == 1
            || !missing.is_multiple_of(mine.len())
        {
            return Ok(false);
        }
        let width = missing / mine.len();
        let mut poll = Poll::new(cancel);
        for &x in mine {
            poll.tick(1)?;
            if self.ids.len() - self.out(x).len() != width {
                return Ok(false);
            }
        }
        let start = sink.out.len();
        let end = start + missing;
        let old = sink.out.capacity();
        if end > old {
            let bytes = end.checked_mul(size_of::<Triple>()).ok_or(Overflow)?;
            if sink.held.try_grow(bytes).is_err() {
                return Ok(false);
            }
            sink.out.reserve_exact(missing);
            if sink.out.capacity() > end {
                sink.held
                    .try_grow((sink.out.capacity() - end) * size_of::<Triple>())?;
            }
            sink.held.shrink(old * size_of::<Triple>());
        }
        while sink.out.len() < end {
            poll.tick(POLL_EVERY)?;
            sink.out
                .resize(end.min(sink.out.len() + POLL_EVERY), [0; 3]);
        }
        sink.out[start..]
            .par_chunks_mut(width)
            .zip(mine.par_iter())
            .try_for_each(|(row, &x)| -> anyhow::Result<()> {
                let mut poll = Poll::new(cancel);
                let a = self.ids[x as usize];
                let mut edges = self.out(x).iter().copied().peekable();
                let mut pos = 0;
                for (z, &b) in self.ids.iter().enumerate() {
                    poll.tick(1)?;
                    if edges.next_if_eq(&(z as u32)).is_none() {
                        row[pos] = if self.reversed { [b, q, a] } else { [a, q, b] };
                        pos += 1;
                    }
                }
                debug_assert_eq!(pos, width);
                Ok(())
            })?;
        sink.total += missing;
        Ok(true)
    }

    /// The pairs `(x, z)` of the transitive closure, for the nodes that emit, that are
    /// not edges, without `x = z` when `irreflexive`, into `sink`.
    fn transitive(
        &self,
        q: u64,
        irreflexive: bool,
        sink: &mut Sink<'_>,
        cancel: Option<&AtomicBool>,
    ) -> anyhow::Result<()> {
        let budget = Arc::clone(sink.budget());
        self.transitive_rows(
            &budget,
            &mut Poll::new(cancel),
            |mine, cyclic, mut targets, scratch, poll| {
                let len = match &targets {
                    Targets::All => self.ids.len(),
                    Targets::Bits(row) => row.len,
                };
                // Fail fast before materializing a component whose missing closure pairs cannot
                // fit in the run's triple room, u32 row address space, or finite local memory
                // budget (accounting for spare graph capacity and reclaimable scratch).
                let mut missing_c = 0usize;
                for &x in mine {
                    poll.tick(1)?;
                    if !self.emits(x) {
                        continue;
                    }
                    let have = self.out(x);
                    let skip_self =
                        cyclic && irreflexive && !sink.g.equiv_plural(self.ids[x as usize]);
                    let have_self = skip_self && have.binary_search(&x).is_ok();
                    let want = len - usize::from(skip_self);
                    let already = have.len() - usize::from(have_self);
                    missing_c = missing_c
                        .checked_add(want.saturating_sub(already))
                        .ok_or(Overflow)?;
                }
                if sink
                    .total
                    .checked_add(missing_c)
                    .is_none_or(|total| total > sink.room)
                {
                    return Err(Overflow.into());
                }
                let pending_missing = sink.out.len().checked_add(missing_c).ok_or(Overflow)?;
                let remaining_rows = (u32::MAX - sink.g.len()) as usize;
                if pending_missing > remaining_rows {
                    anyhow::bail!(
                        "derived tier row id space exhausted: {} + {} exceeds u32::MAX",
                        sink.g.len(),
                        pending_missing
                    );
                }
                let needed = sink.g.min_retained_growth_bytes(pending_missing);
                let reclaimable = self
                    ._held
                    .reserved()
                    .saturating_add(scratch)
                    .saturating_add(sink.held.reserved())
                    .saturating_add(sink.g.held_credit());
                sink.budget()
                    .check_fit_after(reclaimable, needed)
                    .map_err(|e| e.with_context(" (closing a transitive relation)".into()))?;
                if !irreflexive
                    && matches!(targets, Targets::All)
                    && self.parallel_gaps(q, mine, missing_c, sink, cancel)?
                {
                    return Ok(());
                }
                if missing_c != 0 {
                    if let Targets::Bits(row) = &mut targets {
                        row.order(poll)?;
                    }
                    for &x in mine {
                        poll.tick(1)?;
                        if !self.emits(x) {
                            continue;
                        }
                        let have = self.out(x);
                        let a = self.ids[x as usize];
                        let skip_self = irreflexive && !sink.g.equiv_plural(a);
                        let pair = |b| if self.reversed { [b, q, a] } else { [a, q, b] };
                        match &targets {
                            Targets::All => {
                                // Gaps in the sorted adjacency are exactly the missing pairs.
                                let mut start = 0;
                                for end in have.iter().map(|&z| z as usize).chain([len]) {
                                    poll.tick(1)?;
                                    let source = x as usize;
                                    if skip_self && (start..end).contains(&source) {
                                        sink.emit_run(&self.ids[start..source], pair, poll)?;
                                        start = source + 1;
                                    }
                                    if start < end {
                                        sink.emit_run(&self.ids[start..end], pair, poll)?;
                                    }
                                    start = end + 1;
                                }
                            }
                            Targets::Bits(row) => {
                                // Every direct edge also occurs in the positive-length row.
                                let mut edges = have.iter().copied();
                                let mut next = edges.next();
                                for z in row.targets() {
                                    poll.tick(1)?;
                                    if next == Some(z) {
                                        next = edges.next();
                                    } else if !skip_self || z != x {
                                        sink.emit(pair(self.ids[z as usize]))?;
                                    }
                                }
                            }
                        }
                    }
                }
                Ok(())
            },
        )
    }

    /// Visit positive-length reachability once per SCC in reverse topological
    /// order. The visitor may reorder the nonempty words for emission.
    fn transitive_rows(
        &self,
        budget: &Arc<Budget>,
        poll: &mut Poll,
        mut visit: impl FnMut(&[u32], bool, Targets<'_>, usize, &mut Poll) -> anyhow::Result<()>,
    ) -> anyhow::Result<()> {
        let n = self.ids.len();
        let (mut comp, ncomp, mut work) = self.components(budget, poll)?;
        if ncomp == 1 && n > 1 {
            // Reuse Tarjan's charged array for the one ascending member list.
            // A singleton still needs the ordinary self-edge check below.
            for (x, member) in comp.iter_mut().enumerate() {
                poll.tick(1)?;
                *member = x as u32;
            }
            return visit(&comp, true, Targets::All, work.reserved(), poll);
        }
        work.try_grow((n + ncomp + 1) * size_of::<u32>())?;
        let (moff, members) = component_members(&comp, ncomp, poll)?;
        let group = |c: usize| &members[moff[c] as usize..moff[c + 1] as usize];

        // Stream distinct DAG edges twice instead of retaining a second copy
        // of the adjacency. The first pass counts readers and leaves each
        // successor stamped with the number of its last reader.
        work.try_grow(ncomp * (2 * size_of::<u32>() + size_of::<Vec<(u32, u64)>>()))?;
        let mut stamp = vec![u32::MAX; ncomp];
        let mut readers = vec![0u32; ncomp];
        let mut reach = Vec::with_capacity(ncomp);
        for c in 0..ncomp {
            reach.push(Vec::<(u32, u64)>::new());
            for &x in group(c) {
                poll.tick(1)?;
                for &y in self.out(x) {
                    poll.tick(1)?;
                    let d = comp[y as usize] as usize;
                    if d != c && stamp[d] != c as u32 {
                        stamp[d] = c as u32;
                        readers[d] += 1;
                    }
                }
            }
        }

        // Tarjan numbers successors before their predecessors. Thus stamp[c]
        // still names its last reader when we start c, and is free for edge
        // deduplication afterwards. A chain can pass the accumulator directly
        // to its next row, without saving or rescanning any words.
        let mut row = ReachRow::new(n, &mut work)?;
        for c in 0..ncomp {
            let carry = readers[c] == 1 && stamp[c] as usize == c + 1;
            stamp[c] = u32::MAX;
            let mine = group(c);
            let mut cyclic = mine.len() > 1;
            for &x in mine {
                poll.tick(1)?;
                for &y in self.out(x) {
                    poll.tick(1)?;
                    let d = comp[y as usize] as usize;
                    if d == c {
                        cyclic = true;
                    } else if stamp[d] != c as u32 {
                        stamp[d] = c as u32;
                        readers[d] -= 1;
                        // A carried row is already in the accumulator and
                        // has no saved words to union or release.
                        for &(i, bits) in &reach[d] {
                            poll.tick(1)?;
                            row.union_word(i, bits);
                        }
                        if readers[d] == 0 && !reach[d].is_empty() {
                            let bytes = reach[d].capacity() * size_of::<(u32, u64)>();
                            reach[d] = Vec::new();
                            work.shrink(bytes);
                        }
                    }
                }
            }
            // Only a positive-length cycle reaches its own members. An acyclic
            // singleton enters the row for its predecessors after emission.
            if cyclic {
                for &x in mine {
                    poll.tick(1)?;
                    row.union_word(x / 64, 1 << (x % 64));
                }
            }
            visit(mine, cyclic, Targets::Bits(&mut row), work.reserved(), poll)?;
            if !cyclic && readers[c] > 0 {
                let x = mine[0];
                row.union_word(x / 64, 1 << (x % 64));
            }
            if !carry {
                row.drain_into(&mut reach[c], readers[c] > 0, &mut work, poll)?;
            }
        }
        Ok(())
    }

    /// Tarjan's strongly connected components, iteratively: the component of each node
    /// and the number of components, numbered in reverse topological order.
    fn components(
        &self,
        budget: &Arc<Budget>,
        poll: &mut Poll,
    ) -> anyhow::Result<(Vec<u32>, usize, Held)> {
        let n = self.ids.len();
        // index, low, comp, on, and the node and call stacks at their deepest
        let mut work = Held::try_new(
            budget,
            n * (3 * size_of::<u32>()
                + size_of::<bool>()
                + size_of::<u32>()
                + size_of::<(u32, u32)>()),
        )?;
        const NONE: u32 = u32::MAX;
        let mut index = vec![NONE; n];
        let mut low = vec![0u32; n];
        let mut on = vec![false; n];
        let mut comp = vec![NONE; n];
        let mut stack = Vec::with_capacity(n);
        let mut call = Vec::with_capacity(n);
        let mut next = 0u32;
        let mut ncomp = 0u32;
        for root in 0..n as u32 {
            poll.tick(1)?;
            if index[root as usize] != NONE {
                continue;
            }
            call.push((root, self.off[root as usize]));
            index[root as usize] = next;
            low[root as usize] = next;
            next += 1;
            stack.push(root);
            on[root as usize] = true;
            while let Some(&mut (v, ref mut e)) = call.last_mut() {
                poll.tick(1)?;
                let end = self.off[v as usize + 1];
                if *e < end {
                    let w = self.adj[*e as usize];
                    *e += 1;
                    if index[w as usize] == NONE {
                        index[w as usize] = next;
                        low[w as usize] = next;
                        next += 1;
                        stack.push(w);
                        on[w as usize] = true;
                        call.push((w, self.off[w as usize]));
                    } else if on[w as usize] {
                        low[v as usize] = low[v as usize].min(index[w as usize]);
                    }
                    continue;
                }
                call.pop();
                if let Some(&(u, _)) = call.last() {
                    low[u as usize] = low[u as usize].min(low[v as usize]);
                }
                if low[v as usize] == index[v as usize] {
                    loop {
                        poll.tick(1)?;
                        let w = stack.pop().expect("the component's nodes are stacked");
                        on[w as usize] = false;
                        comp[w as usize] = ncomp;
                        if w == v {
                            break;
                        }
                    }
                    ncomp += 1;
                }
            }
        }
        Ok((comp, ncomp as usize, work.split(n * size_of::<u32>())))
    }

    /// The pairs `(x, y)` of the classes of the symmetric and transitive closure, for the
    /// nodes that emit, that are not edges, without `x = y` when `irreflexive`, into
    /// `sink`. `false`, before any pair is emitted, when a class holds two literals with
    /// distinct ids and equal values, where the rules' `notEqual` differs from a
    /// comparison of ids.
    fn equivalence(
        &self,
        q: u64,
        irreflexive: bool,
        terms: &Terms,
        sink: &mut Sink<'_>,
        cancel: Option<&AtomicBool>,
    ) -> anyhow::Result<bool> {
        let n = self.ids.len();
        let mut poll = Poll::new(cancel);
        // Flatten parent in place and reuse the end offsets as cursors.
        let mut work = Held::try_new(sink.budget(), (n * 3 + 1) * size_of::<u32>())?;
        let mut parent: Vec<u32> = (0..n as u32).collect();
        fn find(parent: &mut [u32], mut x: u32) -> u32 {
            while parent[x as usize] != x {
                let p = parent[x as usize];
                parent[x as usize] = parent[p as usize];
                x = p;
            }
            x
        }
        for x in 0..n as u32 {
            poll.tick(self.out(x).len() + 1)?;
            for &y in self.out(x) {
                let (a, b) = (find(&mut parent, x), find(&mut parent, y));
                if a != b {
                    let (lo, hi) = if a < b { (a, b) } else { (b, a) };
                    parent[hi as usize] = lo;
                }
            }
        }
        let mut moff = vec![0u32; n + 1];
        for x in 0..n {
            poll.tick(1)?;
            let root = find(&mut parent, x as u32);
            parent[x] = root;
            moff[root as usize] += 1;
        }
        for i in 0..n {
            poll.tick(1)?;
            moff[i + 1] += moff[i];
        }
        let mut members = vec![0u32; n];
        // Fill backwards to leave each class in ascending local order
        // and the sentinel at n, including when the last root is empty.
        for (x, &root) in parent.iter().enumerate().rev() {
            poll.tick(1)?;
            let end = &mut moff[root as usize];
            *end -= 1;
            members[*end as usize] = x as u32;
        }
        drop(parent);
        work.shrink(n * size_of::<u32>());
        let classes = (0..n).filter_map(|r| {
            let class = &members[moff[r] as usize..moff[r + 1] as usize];
            (class.len() >= 2 && class.iter().any(|&x| self.emits(x))).then_some(class)
        });
        // every class's literals are checked before a pair is emitted, so that a class
        // the rules' `notEqual` treats differently leaves nothing of the predicate merged
        for class in classes.clone() {
            poll.tick(1)?;
            let mut literals = [0u64; 64];
            let mut count = 0;
            for &x in class {
                poll.tick(1)?;
                let id = self.ids[x as usize];
                if terms.kind(id) == Kind::Literal {
                    if count == literals.len() {
                        return Ok(false);
                    }
                    literals[count] = id;
                    count += 1;
                }
            }
            let literals = &literals[..count];
            for (i, &a) in literals.iter().enumerate() {
                if literals[i + 1..].iter().any(|&b| same_value(terms, a, b)) {
                    return Ok(false);
                }
            }
        }
        // Fail fast before emitting any pairs when the exact missing closure exceeds
        // the inferred-triple room, u32 row address space, or additional retained memory
        // beyond spare graph capacity (excluding temporary scratch dropped before commit).
        let mut missing_pairs = 0usize;
        for class in classes.clone() {
            let want = class.len() - usize::from(irreflexive);
            for &x in class {
                poll.tick(1)?;
                if !self.emits(x) {
                    continue;
                }
                let have = self.out(x);
                let have_in_want = if irreflexive && have.binary_search(&x).is_ok() {
                    have.len() - 1
                } else {
                    have.len()
                };
                missing_pairs = missing_pairs
                    .checked_add(want.saturating_sub(have_in_want))
                    .ok_or(Overflow)?;
            }
        }
        if sink
            .total
            .checked_add(missing_pairs)
            .is_none_or(|total| total > sink.room)
        {
            return Err(Overflow.into());
        }
        if missing_pairs == 0 {
            return Ok(true);
        }
        let pending_missing = sink.out.len().checked_add(missing_pairs).ok_or(Overflow)?;
        let remaining_rows = (u32::MAX - sink.g.len()) as usize;
        if pending_missing > remaining_rows {
            anyhow::bail!(
                "derived tier row id space exhausted: {} + {} exceeds u32::MAX",
                sink.g.len(),
                pending_missing
            );
        }
        let needed = sink.g.min_retained_growth_bytes(pending_missing);
        let reclaimable = self
            ._held
            .reserved()
            .saturating_add(work.reserved())
            .saturating_add(sink.held.reserved())
            .saturating_add(sink.g.held_credit());
        sink.budget()
            .check_fit_after(reclaimable, needed)
            .map_err(|e| e.with_context(" (closing a symmetric transitive relation)".into()))?;
        for class in classes {
            poll.tick(1)?;
            // A single full equivalence class has the same sorted gaps
            // as a transitive SCC. The directed emitter reverses some
            // demand programs, whereas equivalence always emits forward.
            if class.len() == n
                && !self.reversed
                && !irreflexive
                && self.parallel_gaps(q, class, missing_pairs, sink, cancel)?
            {
                continue;
            }
            // members are in ascending local order, as the adjacency is
            for &x in class {
                if !self.emits(x) {
                    continue;
                }
                poll.tick(class.len())?;
                let have = self.out(x);
                let mut h = 0;
                for &z in class {
                    if irreflexive && z == x {
                        continue;
                    }
                    while h < have.len() && have[h] < z {
                        h += 1;
                    }
                    if h < have.len() && have[h] == z {
                        continue;
                    }
                    sink.emit([self.ids[x as usize], q, self.ids[z as usize]])?;
                }
            }
        }
        Ok(true)
    }
}

// A directed search tree supplies a predecessor for each missing pair.
// For an equivalence, walk a spanning forest of the input edges in both
// directions. This bounds the walk by the size of the output even when
// almost every pair was already present.
impl Local {
    #[allow(clippy::too_many_arguments)]
    fn record_paths(
        &self,
        g: &mut Graph,
        q: u64,
        first: u32,
        rules: &[CRule],
        transitive: usize,
        symmetric: Option<usize>,
        poll: &mut Poll<'_>,
    ) -> anyhow::Result<()> {
        let n = self.ids.len();
        let mut held = Held::try_new(g.budget(), n * 2 * size_of::<u32>())?;
        let mut seen = vec![u32::MAX; n];
        let mut queue = Vec::with_capacity(n);
        let mut forest = Vec::new();
        if symmetric.is_some() {
            held.try_grow(n * (size_of::<Vec<u32>>() + size_of::<u32>()))?;
            forest.resize_with(n, Vec::new);
            let mut roots: Vec<u32> = (0..n as u32).collect();
            fn root(roots: &mut [u32], mut x: u32) -> u32 {
                while roots[x as usize] != x {
                    let p = roots[x as usize];
                    roots[x as usize] = roots[p as usize];
                    x = p;
                }
                x
            }
            for x in 0..n as u32 {
                for &z in self.out(x) {
                    poll.tick(1)?;
                    let a = root(&mut roots, x);
                    let b = root(&mut roots, z);
                    if a != b {
                        roots[a as usize] = b;
                        push_moved(&mut forest[x as usize], z, &mut held)?;
                        push_moved(&mut forest[z as usize], x, &mut held)?;
                    }
                }
            }
            drop(roots);
            held.shrink(n * size_of::<u32>());
        }
        for x in 0..n as u32 {
            poll.tick(1)?;
            if !self.emits(x) {
                continue;
            }
            queue.clear();
            queue.push(x);
            let mut next = 0;
            while next < queue.len() {
                let y = queue[next];
                next += 1;
                let adj = if symmetric.is_some() {
                    &forest[y as usize][..]
                } else {
                    self.out(y)
                };
                for &z in adj {
                    poll.tick(1)?;
                    if seen[z as usize] == x {
                        continue;
                    }
                    seen[z as usize] = x;
                    if x != z {
                        queue.push(z);
                    }
                    let t = [self.ids[x as usize], q, self.ids[z as usize]];
                    let Some(row) = g.position(&t).filter(|&r| r >= first) else {
                        continue;
                    };
                    // A first hop can be new only when symmetry reversed an
                    // original edge. Longer paths use an already reached prefix.
                    let ri = if y == x {
                        let Some(ri) = symmetric else {
                            continue;
                        };
                        ri
                    } else {
                        transitive
                    };
                    let r = &rules[ri];
                    let [CHead::Triple(s, p, o)] = r.head.as_slice() else {
                        continue;
                    };
                    let mut values = [self.ids[y as usize]; 4];
                    for (slot, v) in [s, p, o].into_iter().zip(t) {
                        if let Slot::Var(i) = slot {
                            values[*i] = v;
                        }
                    }
                    g.record_instance(row, ri, &values[..r.nvars])?;
                }
                if queue.len() == n && seen[x as usize] == x {
                    break;
                }
            }
        }
        Ok(())
    }
}

/// A guarded symmetric rule `(?p G O), (?x ?p ?y) [notLiteral(?y)] -> (?y ?p ?x)`,
/// such as `prp-symp`: returns `(G, O, not_literal_y)`.
fn guarded_symmetric(r: &CRule) -> Option<(u64, u64, bool)> {
    let [CHead::Triple(hs, hp, ho)] = r.head.as_slice() else {
        return None;
    };
    let (y, p, x) = (var(*hs)?, var(*hp)?, var(*ho)?);
    if x == y || p == x || p == y || r.nvars != 3 || r.atoms.len() != 2 {
        return None;
    }
    let not_lit_y = match r.builtins.as_slice() {
        [] => false,
        [b] if b.kind == BuiltinKind::NotLiteral && b.args.as_slice() == [Slot::Var(y)] => true,
        _ => return None,
    };
    let gi = r.atoms.iter().position(|a| {
        a.s == Slot::Var(p) && matches!(a.p, Slot::Const(_)) && matches!(a.o, Slot::Const(_))
    })?;
    let edge = &r.atoms[1 - gi];
    if edge.s != Slot::Var(x) || edge.p != Slot::Var(p) || edge.o != Slot::Var(y) {
        return None;
    }
    let (Slot::Const(gp), Slot::Const(go)) = (r.atoms[gi].p, r.atoms[gi].o) else {
        return None;
    };
    Some((gp, go, not_lit_y))
}

/// A failed fast proof is conservative. Saturation restores surviving facts.
const MAX_PROBE_STEPS: usize = 4096;

/// Visit batch size for operator reachability probes and scans.
const REACH_VISIT_BATCH: u64 = 1024;

/// Reusable, budget-charged scratch workspace for directed explicit-edge reachability
/// probes in [`BaseReach::proves`].
pub(crate) struct ReachScratch {
    seen: FxHashSet<u64>,
    stack: Vec<u64>,
    held: Held,
}

impl ReachScratch {
    pub(crate) fn new(budget: &Arc<Budget>) -> ReachScratch {
        ReachScratch {
            seen: FxHashSet::default(),
            stack: Vec::new(),
            held: Held::new(budget),
        }
    }

    fn clear(&mut self) {
        self.seen.clear();
        self.stack.clear();
    }

    fn insert_seen(&mut self, v: u64) -> Result<bool, BudgetFailure> {
        if self.seen.contains(&v) {
            return Ok(false);
        }
        let (cap, len) = (self.seen.capacity(), self.seen.len());
        let to = table_grown(cap, len, 1);
        if to != cap {
            self.held.try_grow(table_bytes(to, size_of::<u64>()))?;
            self.seen.reserve(1);
            self.held.shrink(table_bytes(cap, size_of::<u64>()));
        }
        Ok(self.seen.insert(v))
    }

    fn push_stack(&mut self, v: u64) -> Result<(), BudgetFailure> {
        push_moved(&mut self.stack, v, &mut self.held)
    }
}

/// Each proof reads the explicit neighbourhood
/// of its source in the post-edit graph. An old derived edge cannot prove itself.
struct BaseReach {
    irreflexive: bool,
    /// A reverse edge may require a non-literal object.
    reverse: Option<bool>,
    /// Only completed, reversible components are safe to reuse for other
    /// sources. A cutoff, directed path or literal guard never populates it.
    components: parking_lot::RwLock<(FxHashMap<u64, u64>, Held)>,
}

impl BaseReach {
    fn proves(
        &self,
        [x, q, z]: Triple,
        g: &Graph,
        terms: &Terms,
        scratch: &mut ReachScratch,
        cancel: Option<&AtomicBool>,
        visit: &mut dyn FnMut(u64) -> anyhow::Result<()>,
    ) -> anyhow::Result<bool> {
        let mut meter = |n| {
            visit(n)?;
            if cancel.is_some_and(|flag| flag.load(Ordering::Relaxed)) {
                anyhow::bail!("reasoning cancelled");
            }
            Ok(())
        };
        meter(0)?;
        if self.irreflexive && x == z {
            return Ok(false);
        }
        // Parallel proofs share one deletion bound. Avoid charging the
        // same component once per worker before any of them can publish it.
        let components = if self.reverse.is_some() {
            {
                let cache = self.components.read();
                if let Some(root) = cache.0.get(&x) {
                    meter(0)?;
                    return Ok(cache.0.get(&z) == Some(root));
                }
            }
            // Recheck under the writer lock in case another proof just
            // finished this component while we waited.
            Some(self.components.write())
        } else {
            None
        };
        if let Some(cache) = &components {
            meter(0)?;
            if let Some(root) = cache.0.get(&x) {
                return Ok(cache.0.get(&z) == Some(root));
            }
        }
        // Complete a demanded symmetric component once so the many surviving
        // pairs of a clique share the traversal. Directed proofs stop on a hit.
        let mut reversible = self.reverse.is_some();
        let found = std::cell::Cell::new(false);
        let mut candidates_held = Held::new(scratch.held.budget());
        scratch.clear();
        scratch.insert_seen(x)?;
        scratch.push_stack(x)?;
        let remaining = std::cell::Cell::new(MAX_PROBE_STEPS);
        while let Some(u) = scratch.stack.pop() {
            meter(1)?;
            for reverse in [false, true] {
                if reverse
                    && self
                        .reverse
                        .is_none_or(|guard| guard && terms.kind(u) == Kind::Literal)
                {
                    continue;
                }
                let (subject, object) = if reverse {
                    (None, Some(u))
                } else {
                    (Some(u), None)
                };
                let mut edge = |t: Triple| -> Result<bool, BudgetFailure> {
                    remaining.set(remaining.get() - 1);
                    let v = if reverse { t[0] } else { t[2] };
                    if self.reverse == Some(true) && terms.kind(t[2]) == Kind::Literal {
                        reversible = false;
                    }
                    // Test the destination before deduplication. A self-pair
                    // requires a positive-length path back to its source.
                    found.set(found.get() || v == z);
                    if found.get() && !reversible {
                        return Ok(true);
                    }
                    if scratch.insert_seen(v)? {
                        scratch.push_stack(v)?;
                    }
                    Ok(false)
                };
                if let Some(base) = g.base() {
                    let mut hit = Ok(false);
                    base.for_each_metered(subject, Some(q), object, &mut meter, |t| {
                        hit = edge(t);
                        matches!(hit, Ok(false)) && remaining.get() != 0
                    })?;
                    if hit? {
                        return Ok(true);
                    }
                    if remaining.get() == 0 {
                        return Ok(found.get());
                    }
                }
                // No derived id can be explicit before the first flag
                // allocation. In particular, skip the entire inferred clique.
                if g.tier().flags.is_empty() {
                    continue;
                }
                let mut pending = 0;
                let (candidates, bytes) = g.try_cands_charged(
                    subject,
                    Some(q),
                    object,
                    g.offset(),
                    g.len(),
                    &mut candidates_held,
                )?;
                for r in candidates.iter() {
                    pending += 1;
                    if pending == REACH_VISIT_BATCH {
                        meter(std::mem::take(&mut pending))?;
                    }
                    if g.alive(r) && g.flagged(r) {
                        let t = g.triple(r);
                        if t[1] == q && t[if reverse { 2 } else { 0 }] == u && edge(t)? {
                            meter(pending)?;
                            return Ok(true);
                        }
                        if remaining.get() == 0 {
                            meter(pending)?;
                            return Ok(found.get());
                        }
                    }
                }
                drop(candidates);
                candidates_held.shrink(bytes);
                meter(pending)?;
            }
        }
        if reversible
            && (scratch.seen.len() > 1 || (x == z && found.get()))
            && let Some(mut cache) = components
        {
            let (roots, held) = &mut *cache;
            // Admit all labels before inserting any. A failed reservation
            // must leave no partial component for another proof to consult.
            let required = roots.len() + scratch.seen.len();
            if required > roots.capacity() {
                let bytes = |cap| table_bytes(cap, size_of::<(u64, u64)>());
                let old = bytes(roots.capacity());
                held.try_grow(bytes(table_capacity(required)))?;
                roots.reserve(scratch.seen.len());
                held.shrink(old);
            }
            meter(0)?;
            roots.extend(scratch.seen.iter().map(|&node| (node, x)));
        }
        Ok(found.get())
    }
}

/// Aggregate of all active closure operators currently governing a predicate `q`.
#[derive(Clone, Copy)]
struct Covering {
    any_equiv: bool,
    all_irreflexive: bool,
}

/// Confirmed explicit-edge reachability structures for one operator-governed predicate,
/// holding the budget charge for the `Vec<BaseReach>` backing buffer alongside each entry.
struct PredReaches {
    reaches: Vec<BaseReach>,
    _held: Held,
}

/// Operator-maintained transitive and equivalence relations during incremental deletion
/// (F23 Phase 4, item 837 / item 521 second half).
pub(crate) struct DeletionOps {
    ops: Vec<Op>,
    /// guarded symmetric rules `(gp, go, not_literal_y)` such as `prp-symp`
    guarded_sym: Vec<(u64, u64, bool)>,
    /// per predicate `q` materialized on demand: confirmed explicit-edge reachability
    /// structures (empty if all covering operators have derived, non-explicit guards)
    base_graphs: FxHashMap<u64, PredReaches>,
    /// exact budget charge for `base_graphs`'s hash table allocation (tracks live buckets
    /// across tombstone-producing removals)
    base_graphs_held: Held,
    /// guarded triples `(q, gp, go)` that were deleted in a dead-guard batch
    dead_guards: FxHashSet<(u64, u64, u64)>,
    /// predicates whose live derived facts were scanned once for operator consequences
    scanned_all: FxHashSet<u64>,
    /// operator predicates that lost facts during deletion, so saturation resets their marks
    dirty: FxHashSet<u64>,
    /// budget charge for `dirty`, moved out alongside it into forward saturation
    dirty_held: Held,
    /// dead edges seen per operator predicate so far
    dead_counts: FxHashMap<u64, usize>,
    /// budget charge for insert-only bookkeeping tables (`dead_guards`, `scanned_all`,
    /// `dead_counts`)
    held: Held,
}

impl DeletionOps {
    /// Detect active closure operators for incremental deletion, disabling any operator
    /// whose predicate currently meets literal value ambiguity so its rules stay with the
    /// join evaluator. All base-tier and derived-tier scans are metered against `visit`
    /// and poll `cancel`.
    pub(crate) fn detect(
        rules: &[CRule],
        g: &Graph,
        terms: &Terms,
        budget: &Arc<Budget>,
        cancel: Option<&AtomicBool>,
        visit: &mut dyn FnMut(u64) -> anyhow::Result<()>,
    ) -> anyhow::Result<Option<DeletionOps>> {
        if cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
            anyhow::bail!("reasoning cancelled");
        }
        let Some(mut closures) = Closures::detect(rules, terms, None, None)? else {
            return Ok(None);
        };
        let guarded_sym: Vec<(u64, u64, bool)> =
            rules.iter().filter_map(guarded_symmetric).collect();
        for op in &mut closures.ops {
            let unsafe_lits = match (op.over, op.shape) {
                // Match `Local::equivalence`: check ambiguous literals unconditionally so
                // a symmetric rule with `notEqual` paired with an unfiltered transitive
                // rule is also covered.
                (Over::Fixed(c), Shape::Equivalence) => {
                    Self::pred_has_ambiguous_literals(g, c, terms, cancel, visit)?
                }
                (Over::Fixed(c), Shape::Transitive) if op.irreflexive => {
                    Self::pred_has_literal_subject(g, c, terms, cancel, visit)?
                }
                (Over::Guarded(gp, go), Shape::Transitive) if op.irreflexive => {
                    Self::guarded_has_literal_subject(g, gp, go, terms, budget, cancel, visit)?
                }
                _ => false,
            };
            if unsafe_lits {
                op.off = true;
            }
        }
        closures.ops.retain(|op| !op.off);
        if closures.ops.is_empty() {
            return Ok(None);
        }
        Ok(Some(DeletionOps {
            ops: closures.ops,
            guarded_sym,
            base_graphs: FxHashMap::default(),
            base_graphs_held: Held::new(budget),
            dead_guards: FxHashSet::default(),
            scanned_all: FxHashSet::default(),
            dirty: FxHashSet::default(),
            dirty_held: Held::new(budget),
            dead_counts: FxHashMap::default(),
            held: Held::new(budget),
        }))
    }

    fn pred_has_literal_subject(
        g: &Graph,
        q: u64,
        terms: &Terms,
        cancel: Option<&AtomicBool>,
        visit: &mut dyn FnMut(u64) -> anyhow::Result<()>,
    ) -> anyhow::Result<bool> {
        if cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
            anyhow::bail!("reasoning cancelled");
        }
        // Predicate scans commonly repeat a subject for a whole fanout.
        // Cache only a completed negative test. Every row is still metered.
        let mut nonliteral = None;
        let mut literal = |id| {
            if nonliteral == Some(id) {
                return false;
            }
            if terms.kind(id) == Kind::Literal {
                return true;
            }
            nonliteral = Some(id);
            false
        };
        if let Some(base) = g.base() {
            let mut found = false;
            let mut base_meter = |n: u64| -> anyhow::Result<()> {
                visit(n)?;
                if cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
                    anyhow::bail!("reasoning cancelled");
                }
                Ok(())
            };
            base.for_each_metered(None, Some(q), None, &mut base_meter, |t| {
                if literal(t[0]) {
                    found = true;
                    return false;
                }
                true
            })?;
            if found {
                return Ok(true);
            }
        }
        let mut poll = Poll::new(cancel);
        let mut pending: u64 = 0;
        let c = g.cands(None, Some(q), None, g.offset(), g.len());
        for r in c.iter() {
            pending += 1;
            if pending >= REACH_VISIT_BATCH {
                visit(std::mem::take(&mut pending))?;
                if cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
                    anyhow::bail!("reasoning cancelled");
                }
            }
            poll.tick(1)?;
            if g.alive(r) {
                let t = g.triple(r);
                if t[1] == q && literal(t[0]) {
                    if pending > 0 {
                        visit(pending)?;
                    }
                    return Ok(true);
                }
            }
        }
        if pending > 0 {
            visit(pending)?;
        }
        Ok(false)
    }

    fn pred_has_ambiguous_literals(
        g: &Graph,
        q: u64,
        terms: &Terms,
        cancel: Option<&AtomicBool>,
        visit: &mut dyn FnMut(u64) -> anyhow::Result<()>,
    ) -> anyhow::Result<bool> {
        if cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
            anyhow::bail!("reasoning cancelled");
        }
        let mut lits = [0u64; 64];
        let mut n_lits = 0usize;
        // Retain one previous endpoint per position on the stack.
        // A repeated literal has already passed the distinct-value check.
        let mut previous = [None; 2];
        let mut see = |pos: usize, id: u64| -> bool {
            if previous[pos].replace(id) == Some(id) {
                return false;
            }
            if terms.kind(id) != Kind::Literal {
                return false;
            }
            let cur = &lits[..n_lits];
            if cur.contains(&id) {
                return false;
            }
            if n_lits >= lits.len() || cur.iter().any(|&other| same_value(terms, id, other)) {
                return true;
            }
            lits[n_lits] = id;
            n_lits += 1;
            false
        };
        if let Some(base) = g.base() {
            let mut bad = false;
            let mut base_meter = |n: u64| -> anyhow::Result<()> {
                visit(n)?;
                if cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
                    anyhow::bail!("reasoning cancelled");
                }
                Ok(())
            };
            base.for_each_metered(None, Some(q), None, &mut base_meter, |t| {
                if see(0, t[0]) || see(1, t[2]) {
                    bad = true;
                    return false;
                }
                true
            })?;
            if bad {
                return Ok(true);
            }
        }
        let mut poll = Poll::new(cancel);
        let mut pending: u64 = 0;
        let c = g.cands(None, Some(q), None, g.offset(), g.len());
        for r in c.iter() {
            pending += 1;
            if pending >= REACH_VISIT_BATCH {
                visit(std::mem::take(&mut pending))?;
                if cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
                    anyhow::bail!("reasoning cancelled");
                }
            }
            poll.tick(1)?;
            if g.alive(r) {
                let t = g.triple(r);
                if t[1] == q && (see(0, t[0]) || see(1, t[2])) {
                    if pending > 0 {
                        visit(pending)?;
                    }
                    return Ok(true);
                }
            }
        }
        if pending > 0 {
            visit(pending)?;
        }
        Ok(false)
    }

    fn guarded_has_literal_subject(
        g: &Graph,
        gp: u64,
        go: u64,
        terms: &Terms,
        budget: &Arc<Budget>,
        cancel: Option<&AtomicBool>,
        visit: &mut dyn FnMut(u64) -> anyhow::Result<()>,
    ) -> anyhow::Result<bool> {
        if cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
            anyhow::bail!("reasoning cancelled");
        }
        let mut preds_held = Held::new(budget);
        let mut preds: Vec<u64> = Vec::new();
        if let Some(base) = g.base() {
            let mut err: Option<BudgetFailure> = None;
            let mut base_meter = |n: u64| -> anyhow::Result<()> {
                visit(n)?;
                if cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
                    anyhow::bail!("reasoning cancelled");
                }
                Ok(())
            };
            base.for_each_metered(None, Some(gp), Some(go), &mut base_meter, |t| {
                if let Err(e) = push_moved(&mut preds, t[0], &mut preds_held) {
                    err = Some(e);
                    return false;
                }
                true
            })?;
            if let Some(e) = err {
                return Err(e.into());
            }
        }
        let mut poll = Poll::new(cancel);
        let mut pending: u64 = 0;
        let c = g.cands(None, Some(gp), Some(go), g.offset(), g.len());
        for r in c.iter() {
            pending += 1;
            if pending >= REACH_VISIT_BATCH {
                visit(std::mem::take(&mut pending))?;
                if cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
                    anyhow::bail!("reasoning cancelled");
                }
            }
            poll.tick(1)?;
            if g.alive(r) {
                let t = g.triple(r);
                if t[1] == gp && t[2] == go {
                    push_moved(&mut preds, t[0], &mut preds_held)?;
                }
            }
        }
        if pending > 0 {
            visit(pending)?;
        }
        preds.sort_unstable();
        preds.dedup();
        let mut found = false;
        for &q in &preds {
            if Self::pred_has_literal_subject(g, q, terms, cancel, visit)? {
                found = true;
                break;
            }
        }
        drop(preds);
        drop(preds_held);
        Ok(found)
    }

    /// Whether rule `ri` is maintained by an active closure operator.
    pub(crate) fn replaces(&self, ri: usize) -> bool {
        self.ops.iter().any(|op| !op.off && op.rules.contains(&ri))
    }

    /// Whether `t` is currently present as an explicit fact (in the base tier or as a
    /// live flagged row in the derived tier).
    fn is_explicit(g: &Graph, t: &Triple) -> anyhow::Result<bool> {
        if g.position(t).is_some_and(|r| g.flagged(r)) {
            return Ok(true);
        }
        g.base().map_or(Ok(false), |b| b.contains(t))
    }

    /// Whether `t` is currently alive in `g` (base or derived).
    fn is_alive(g: &Graph, t: &Triple) -> anyhow::Result<bool> {
        g.try_contains(t)
    }

    /// Aggregate of all active operators governing predicate `q` in `g`. A guard that
    /// cannot be read is an error, since an operator taken as inactive would leave its
    /// pairs in the closure.
    fn covering(&self, q: u64, g: &Graph) -> anyhow::Result<Option<Covering>> {
        let mut found = false;
        let mut any_equiv = false;
        let mut all_irreflexive = true;
        for op in &self.ops {
            if op.off {
                continue;
            }
            let active = match op.over {
                Over::Fixed(c) => c == q,
                Over::Guarded(gp, go) => {
                    !self.dead_guards.contains(&(q, gp, go)) && Self::is_alive(g, &[q, gp, go])?
                }
            };
            if active {
                found = true;
                any_equiv |= op.shape == Shape::Equivalence;
                all_irreflexive &= op.irreflexive;
            }
        }
        Ok(found.then_some(Covering {
            any_equiv,
            all_irreflexive,
        }))
    }

    /// Whether predicate `q` is governed by an active closure operator.
    pub(crate) fn is_governed(&self, q: u64, g: &Graph) -> anyhow::Result<bool> {
        Ok(self.covering(q, g)?.is_some())
    }

    /// Ensure the confirmed explicit-edge reachability structures for predicate `q` are
    /// built over all active covering operators whose guard is explicit. Operators whose
    /// guard is derived (non-explicit) stay governed for consequences and `dirty_preds`,
    /// without fast-proving pairs via `base_graphs` or poisoning `Search::unprovable`.
    pub(crate) fn ensure_pred(
        &mut self,
        q: u64,
        g: &Graph,
        budget: &Arc<Budget>,
        cancel: Option<&AtomicBool>,
        visit: &mut dyn FnMut(u64) -> anyhow::Result<()>,
    ) -> anyhow::Result<()> {
        if self.base_graphs.contains_key(&q) {
            return Ok(());
        }
        if cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
            anyhow::bail!("reasoning cancelled");
        }
        let mut reaches_held = Held::new(budget);
        let mut reaches = Vec::new();
        let mut symmetric = None;
        for &(gp, go, guard) in &self.guarded_sym {
            if Self::is_explicit(g, &[q, gp, go])? {
                symmetric = Some(symmetric.unwrap_or(true) && guard);
            }
        }
        // A stronger direction subsumes a weaker one only with the same
        // self-pair policy. Keep the modes separate when the policies differ.
        for irreflexive in [false, true] {
            let mut governed = false;
            let mut reverse = symmetric;
            for op in &self.ops {
                if op.off || op.irreflexive != irreflexive {
                    continue;
                }
                let explicit = match op.over {
                    Over::Fixed(c) => c == q,
                    Over::Guarded(gp, go) => {
                        !self.dead_guards.contains(&(q, gp, go))
                            && Self::is_explicit(g, &[q, gp, go])?
                    }
                };
                if explicit {
                    governed = true;
                    if matches!(op.shape, Shape::Equivalence) {
                        reverse = Some(false);
                    }
                }
            }
            if governed {
                push_moved(
                    &mut reaches,
                    BaseReach {
                        irreflexive,
                        reverse,
                        components: parking_lot::RwLock::new((
                            FxHashMap::default(),
                            Held::new(budget),
                        )),
                    },
                    &mut reaches_held,
                )?;
            }
        }
        reserve_map_rehash(&mut self.base_graphs, &q, &mut self.base_graphs_held)?;
        self.base_graphs.insert(
            q,
            PredReaches {
                reaches,
                _held: reaches_held,
            },
        );
        visit(0)?;
        Ok(())
    }

    /// A read-only, bounded search over the explicit post-edit edges.
    pub(crate) fn proved_by_base(
        &self,
        t: &Triple,
        g: &Graph,
        terms: &Terms,
        scratch: &mut ReachScratch,
        cancel: Option<&AtomicBool>,
        visit: &mut dyn FnMut(u64) -> anyhow::Result<()>,
    ) -> anyhow::Result<bool> {
        let Some(pred) = self.base_graphs.get(&t[1]) else {
            return Ok(false);
        };
        for r in &pred.reaches {
            if r.proves(*t, g, terms, scratch, cancel, visit)? {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Enumerate operator consequences of `dead` while `dead` rows are still live in `g`.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn consequences(
        &mut self,
        dead: &[Triple],
        g: &Graph,
        terms: &Terms,
        budget: &Arc<Budget>,
        cancel: Option<&AtomicBool>,
        visit: &mut dyn FnMut(u64) -> anyhow::Result<()>,
        out: &mut dyn FnMut(Triple) -> anyhow::Result<()>,
    ) -> anyhow::Result<()> {
        if cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
            anyhow::bail!("reasoning cancelled");
        }
        let mut poll = Poll::new(cancel);
        let mut scratch = ReachScratch::new(budget);
        let mut pending: u64 = 0;
        // 1. Dead guards invalidate the operator for those predicates: emit all live
        //    non-explicit derived facts of each such predicate.
        let mut dead_guards_held = Held::new(budget);
        let mut dead_guards: Vec<u64> = Vec::new();
        for op in &self.ops {
            if let Over::Guarded(gp, go) = op.over {
                for d in dead {
                    if d[1] == gp && d[2] == go {
                        let q = d[0];
                        insert_set_one(&mut self.dead_guards, (q, gp, go), &mut self.held)?;
                        self.base_graphs.remove(&q);
                        push_moved(&mut dead_guards, q, &mut dead_guards_held)?;
                    }
                }
            }
        }
        dead_guards.sort_unstable();
        dead_guards.dedup();
        for q in dead_guards {
            insert_set_one(&mut self.dirty, q, &mut self.dirty_held)?;
            insert_set_one(&mut self.scanned_all, q, &mut self.held)?;
            visit(0)?;
            let c = g.cands(None, Some(q), None, g.offset(), g.len());
            for r in c.iter() {
                poll.tick(1)?;
                pending += 1;
                if pending >= REACH_VISIT_BATCH {
                    visit(std::mem::take(&mut pending))?;
                    if cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
                        anyhow::bail!("reasoning cancelled");
                    }
                }
                if g.alive(r) && !g.flagged(r) {
                    let t = g.triple(r);
                    if t[1] == q {
                        out(t)?;
                    }
                }
            }
        }
        drop(dead_guards_held);
        // 2. Group dead edges by governed predicate `q`, charging before growth.
        let mut by_pred_held = Held::new(budget);
        let mut by_pred: FxHashMap<u64, (Covering, Vec<Triple>)> = FxHashMap::default();
        for &d in dead {
            if let Some(cov) = self.covering(d[1], g)? {
                if !by_pred.contains_key(&d[1]) {
                    reserve_one(&mut by_pred, &mut by_pred_held)?;
                }
                let entry = by_pred.entry(d[1]).or_insert_with(|| (cov, Vec::new()));
                push_moved(&mut entry.1, d, &mut by_pred_held)?;
            }
        }
        // 3. Emit operator consequences for each affected predicate.
        let mut memo = Memo::default();
        for (q, (cov, edges)) in by_pred {
            insert_set_one(&mut self.dirty, q, &mut self.dirty_held)?;
            if self.scanned_all.contains(&q) {
                continue;
            }
            // Ensure `base_graphs[q]` exists for any explicit-guard operators so we skip
            // surviving pairs immediately.
            self.ensure_pred(q, g, budget, cancel, visit)?;
            reserve_map_one(&mut self.dead_counts, &q, &mut self.held)?;
            let total = self.dead_counts.entry(q).or_default();
            *total = total.saturating_add(edges.len());
            let total_dead = *total;
            visit(0)?;
            if total_dead <= 32 && edges.len() <= 32 {
                // Small deletion: 1-step operator consequences via the graph indexes.
                let visit_cell = std::cell::RefCell::new(&mut *visit);
                let mut meter = |n: u64| -> anyhow::Result<()> {
                    (visit_cell.borrow_mut())(n)?;
                    if cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
                        anyhow::bail!("reasoning cancelled");
                    }
                    Ok(())
                };
                let mut emit = |cand: Triple| -> anyhow::Result<()> {
                    pending += 1;
                    if pending >= REACH_VISIT_BATCH {
                        (visit_cell.borrow_mut())(std::mem::take(&mut pending))?;
                        if cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
                            anyhow::bail!("reasoning cancelled");
                        }
                    }
                    if cov.all_irreflexive && cand[0] == cand[2] {
                        return Ok(());
                    }
                    let mut v_cb = |n: u64| (visit_cell.borrow_mut())(n);
                    if g.position(&cand).is_some_and(|r| !g.flagged(r))
                        && !self.proved_by_base(&cand, g, terms, &mut scratch, cancel, &mut v_cb)?
                    {
                        out(cand)?;
                    }
                    Ok(())
                };
                for d in &edges {
                    let (u, v) = (d[0], d[2]);
                    if cov.any_equiv {
                        emit([v, q, u])?;
                    }
                    g.each_subject_metered(&mut memo, q, u, g.len(), &mut meter, |x| {
                        poll.tick(1)?;
                        emit([x, q, v])?;
                        Ok(true)
                    })?;
                    g.each_object_metered(&mut memo, v, q, g.len(), &mut meter, |z| {
                        poll.tick(1)?;
                        emit([u, q, z])?;
                        Ok(true)
                    })?;
                }
            } else {
                // Larger deletion (e.g. a bridge split in a clique): one linear scan of
                // live non-explicit derived rows of `q`, skipping pairs proved by
                // `base_graphs[q]`, with each proof charged to the deletion bound.
                insert_set_one(&mut self.scanned_all, q, &mut self.held)?;
                visit(0)?;
                let c = g.cands(None, Some(q), None, g.offset(), g.len());
                for r in c.iter() {
                    poll.tick(1)?;
                    pending += 1;
                    if pending >= REACH_VISIT_BATCH {
                        visit(std::mem::take(&mut pending))?;
                        if cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
                            anyhow::bail!("reasoning cancelled");
                        }
                    }
                    if g.alive(r) && !g.flagged(r) {
                        let t = g.triple(r);
                        if t[1] == q
                            && !self.proved_by_base(&t, g, terms, &mut scratch, cancel, visit)?
                        {
                            out(t)?;
                        }
                    }
                }
            }
        }
        if pending > 0 {
            visit(pending)?;
        }
        if let Some(base) = g.base() {
            base.add_scans(memo.scans);
        }
        Ok(())
    }

    pub(crate) fn dirty_preds(&self) -> impl Iterator<Item = u64> + '_ {
        self.dirty.iter().copied()
    }

    /// Move out the operator predicates that lost facts during deletion together with
    /// their budget charge, so forward saturation resets their marks without copying into
    /// an uncharged buffer.
    pub(crate) fn take_dirty_preds(self) -> (FxHashSet<u64>, Held) {
        (self.dirty, self.dirty_held)
    }
}

#[cfg(test)]
#[path = "closure_tests.rs"]
mod tests;

#[cfg(test)]
mod directed_tests {
    use super::*;

    fn chain(n: u32) -> Local {
        path_with_returns(n, &[])
    }

    fn path_with_returns(n: u32, returns: &[(u64, u64)]) -> Local {
        let mut b = Builder::new(&Budget::unlimited());
        for i in 1..n {
            b.edge(u64::from(i - 1), u64::from(i)).unwrap();
        }
        for &(x, z) in returns {
            b.edge(x, z).unwrap();
        }
        b.finish(Vec::new()).unwrap()
    }

    /// An input past 32-bit counts is refused instead of wrapping its offsets, and not
    /// with a memory error, which a run answers by deriving again without records.
    #[test]
    fn a_relation_past_the_local_index_is_refused() {
        index_room(u32::MAX as usize).unwrap();
        for n in [u32::MAX as usize + 1, 1 << 33] {
            let e: anyhow::Error = index_room(n).unwrap_err().into();
            assert!(e.to_string().contains("32-bit index"), "{e}");
            assert!(!e.is::<crate::budget::MemoryExceeded>());
            assert!(e.is::<crate::budget::CapacityExceeded>());
            assert!(BudgetFailure::from_anyhow(&e).is_none());
        }
    }

    /// The sort of a predicate's merged pairs stops with a cancelled run.
    #[test]
    fn indexing_the_merged_pairs_observes_cancellation() {
        let budget = Budget::unlimited();
        let mut g = Graph::with_capacity(0);
        g.charge_to(&budget).unwrap();
        let cancel = AtomicBool::new(false);
        let mut sink = Sink::new(&mut g, &budget, 0, usize::MAX);
        sink.cancel = Some(&cancel);
        for i in 0..3000 {
            sink.emit([i, 8, i + 1]).unwrap();
        }
        cancel.store(true, Ordering::Relaxed);
        let e = sink.finish().unwrap_err();
        assert_eq!(e.to_string(), "reasoning cancelled");
    }

    #[test]
    fn one_component_emits_only_sorted_gaps_and_checks_room_first() {
        // Only sources 0 and 2 emit. The extra edges include a diagonal,
        // a duplicate, and a gap on either side of an existing edge.
        let mut local = path_with_returns(5, &[(4, 0), (0, 0), (0, 3), (0, 3), (2, 1)]);
        local.emit = vec![true, false, true, false, false];
        local.reversed = true;
        for filtered in [false, true] {
            let mut expected = vec![[2, 7, 0], [4, 7, 0], [0, 7, 2]];
            if !filtered {
                expected.push([2, 7, 2]);
            }
            expected.push([4, 7, 2]);
            let budget = Budget::unlimited();
            let mut g = Graph::default();
            let mut sink = Sink::new(&mut g, &budget, 0, expected.len() - 1);
            let err = local.transitive(7, filtered, &mut sink, None).unwrap_err();
            assert!(err.is::<Overflow>());
            assert_eq!(sink.total, 0);
            assert_eq!(budget.used(), 0);
            sink.room = expected.len();
            sink.batch = expected.len() + 1;
            local.transitive(7, filtered, &mut sink, None).unwrap();
            assert_eq!(sink.out, expected);
            drop(sink);
            assert_eq!(budget.used(), 0);
        }
    }

    #[test]
    fn parallel_full_component_preserves_prefix_and_source_order() {
        let mut local = path_with_returns(300, &[(299, 0)]);
        local.reversed = true;
        let budget = Budget::unlimited();
        let mut graph = Graph::default();
        let mut sink = Sink::new(&mut graph, &budget, 0, 300 * 299 + 1);
        sink.batch = sink.room + 1;
        sink.emit([9, 5, 1]).unwrap();
        rayon::ThreadPoolBuilder::new()
            .num_threads(2)
            .build()
            .unwrap()
            .install(|| {
                local.transitive(7, false, &mut sink, None).unwrap();
            });
        let expected = (0..300).flat_map(|x| {
            (0..300)
                .filter(move |&z| z != (x + 1) % 300)
                .map(move |z| [z, 7, x])
        });
        assert_eq!(sink.total, sink.room);
        assert_eq!(sink.out[0], [9, 5, 1]);
        assert!(sink.out[1..].iter().copied().eq(expected));
    }

    #[test]
    fn full_component_keeps_pair_order_across_batch_boundaries() {
        let local = path_with_returns(67, &[(66, 0)]);
        let budget = Budget::unlimited();
        let mut graph = Graph::try_with_capacity(0, &budget).unwrap();
        let mut sink = Sink::new(&mut graph, &budget, 0, 67 * 66);
        sink.batch = 79;
        local.transitive(7, false, &mut sink, None).unwrap();
        assert_eq!(sink.merges, 67 * 66 / 79);
        assert_eq!(sink.finish().unwrap(), 67 * 66);
        let expected = (0..67).flat_map(|x| {
            (0..67)
                .filter(move |&z| z != (x + 1) % 67)
                .map(move |z| [x, 7, z])
        });
        assert!(graph.facts().eq(expected));
    }

    #[test]
    fn filtered_cycle_keeps_the_diagonal_of_a_plural_class() {
        let budget = Budget::unlimited();
        let mut equiv =
            crate::equiv::EquivTable::new(8, true, FxHashSet::default(), &budget).unwrap();
        equiv.union(0, 9).unwrap();
        let mut g = Graph::default();
        g.set_equiv(Some(equiv));
        let mut sink = Sink::new(&mut g, &budget, 0, 1);
        sink.batch = 2;
        path_with_returns(2, &[(1, 0)])
            .transitive(7, true, &mut sink, None)
            .unwrap();
        assert_eq!(sink.out, [[0, 7, 0]]);
    }

    #[test]
    fn singleton_needs_a_self_edge_for_positive_length_reachability() {
        for cyclic in [false, true] {
            let budget = Budget::unlimited();
            let mut b = Builder::new(&budget);
            b.node(0).unwrap();
            if cyclic {
                b.edge(0, 0).unwrap();
            }
            let local = b.finish(Vec::new()).unwrap();
            let mut count = 0;
            local
                .transitive_rows(
                    &budget,
                    &mut Poll::new(None),
                    |mine, cycle, targets, _, _| {
                        assert_eq!(mine, &[0]);
                        assert_eq!(cycle, cyclic);
                        let Targets::Bits(row) = targets else {
                            panic!("singleton skipped the self-edge check");
                        };
                        assert!(row.targets().eq(cyclic.then_some(0)));
                        count += 1;
                        Ok(())
                    },
                )
                .unwrap();
            assert_eq!(count, 1);
        }
    }

    #[test]
    fn deep_chain_has_exact_strict_suffixes() {
        let budget = Budget::unlimited();
        let mut count = 0;
        // Compare every row with the exact suffix, without retaining 50M triples.
        const N: usize = 10_000;
        chain(N as u32)
            .transitive_rows(&budget, &mut Poll::new(None), |mine, cyclic, row, _, _| {
                let Targets::Bits(row) = row else {
                    panic!("an acyclic chain cannot reach all nodes");
                };
                assert!(!cyclic);
                let x = mine[0] as usize;
                assert_eq!(mine.len(), 1);
                assert_eq!(row.len, N - x - 1);
                for (i, &bits) in row.words.iter().enumerate() {
                    let start = i * 64;
                    let end = (start + 64).min(N);
                    let lower = (x + 1).clamp(start, end);
                    let mask = |k: usize| u64::MAX.checked_shl((k - start) as u32).unwrap_or(0);
                    assert_eq!(bits, mask(lower) & !mask(end));
                }
                count += row.len;
                Ok(())
            })
            .unwrap();
        assert_eq!(count, N * (N - 1) / 2);
        assert_eq!(budget.used(), 0);

        // An adorned query emits only one source, even on a much deeper chain.
        let mut deep = chain(100_000);
        deep.emit = vec![false; deep.ids.len()];
        deep.emit[0] = true;
        let mut g = Graph::default();
        let mut sink = Sink::new(&mut g, &budget, 0, 99_998);
        sink.batch = 100_000;
        deep.transitive(7, false, &mut sink, None).unwrap();
        assert!(sink.out.iter().copied().eq((2..100_000).map(|z| [0, 7, z])));
    }

    #[test]
    fn shared_descendants_admit_every_word_before_allocation() {
        // Every leaf must save a row until both predecessors have read it.
        let mut b = Builder::new(&Budget::unlimited());
        for i in 2..132 {
            b.edge(0, i).unwrap();
            b.edge(1, i).unwrap();
        }
        check_scratch(&b.finish(Vec::new()).unwrap());
    }

    #[test]
    fn directed_scratch_is_pre_admitted_and_released() {
        for local in [
            path_with_returns(130, &[(129, 0)]),
            chain(130),
            path_with_returns(130, &[(49, 0), (128, 72)]),
        ] {
            check_scratch(&local);
        }
    }

    fn check_scratch(local: &Local) {
        let run = |budget: &Arc<Budget>| {
            local.transitive_rows(budget, &mut Poll::new(None), |_, _, _, _, _| Ok(()))
        };
        // Below 16 KiB the budget admits exact bytes, without spare credit.
        let budget = Budget::new(Some(16_383));
        let (result, allocated) = crate::alloc_probe::peak_of(|| run(&budget));
        result.unwrap();
        assert_eq!(allocated, budget.peak());
        assert_eq!(budget.used(), 0);
        let tight = Budget::new(Some(allocated - 1));
        let (result, peak) = crate::alloc_probe::peak_of(|| run(&tight));
        assert!(result.unwrap_err().is::<crate::budget::MemoryExceeded>());
        assert!(peak < allocated);
        assert_eq!(tight.used(), 0);
        let exact = Budget::new(Some(allocated));
        run(&exact).unwrap();
        assert_eq!(exact.used(), 0);
    }

    #[test]
    fn sparse_word_order_is_cancellable_and_preserves_target_order() {
        let budget = Budget::unlimited();
        let mut work = Held::new(&budget);
        let mut row = ReachRow::new(64 * 64, &mut work).unwrap();
        for i in (0..64).rev() {
            row.union_word(i, 1);
        }
        let cancel = AtomicBool::new(false);
        let mut poll = Poll::new(Some(&cancel));
        poll.tick(1).unwrap();
        cancel.store(true, Ordering::Relaxed);
        assert_eq!(
            row.order(&mut poll).unwrap_err().to_string(),
            "reasoning cancelled"
        );
        cancel.store(false, Ordering::Relaxed);
        row.order(&mut poll).unwrap();
        assert!(row.targets().eq((0..64).map(|i| i * 64)));
    }

    #[test]
    fn cancellation_during_dag_propagation_releases_scratch() {
        let budget = Budget::unlimited();
        let cancel = AtomicBool::new(false);
        let mut rows = 0;
        let error = chain(10_000)
            .transitive_rows(&budget, &mut Poll::new(Some(&cancel)), |_, _, _, _, _| {
                rows += 1;
                cancel.store(true, Ordering::Relaxed);
                Ok(())
            })
            .unwrap_err();
        assert_eq!(error.to_string(), "reasoning cancelled");
        assert!((1..=32).contains(&rows));
        assert_eq!(budget.used(), 0);
    }

    #[test]
    fn cancellation_stops_directed_emission_within_32_steps() {
        for local in [
            path_with_returns(256, &[(255, 0)]),
            chain(256),
            path_with_returns(256, &[(80, 0), (255, 192)]),
        ] {
            check_cancellation(&local);
        }
    }

    fn check_cancellation(local: &Local) {
        // Scratch and the first 1,024 triples fit in the first 64 KiB lease.
        // The next output buffer growth triggers cancellation synchronously.
        let cancel = Arc::new(AtomicBool::new(false));
        let signal = cancel.clone();
        let reserved = AtomicUsize::new(0);
        let parent = sparkles_budget::MemoryDomain::new().parent(
            move |bytes| {
                if reserved.fetch_add(bytes as usize, Ordering::Relaxed) != 0 {
                    signal.store(true, Ordering::Relaxed);
                }
                Ok(())
            },
            |_| {},
        );
        let budget = Budget::with_parent(Some(64 << 20), Some(parent));
        let mut g = Graph::default();
        let mut sink = Sink::new(&mut g, &budget, 0, usize::MAX);
        sink.batch = 65_536;
        let error = local
            .transitive(7, false, &mut sink, Some(&cancel))
            .unwrap_err();
        assert_eq!(error.to_string(), "reasoning cancelled");
        assert!((1025..=1056).contains(&sink.total), "{}", sink.total);
        drop(sink);
        assert_eq!(budget.used(), 0);
    }
}
