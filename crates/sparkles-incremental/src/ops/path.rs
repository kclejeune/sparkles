//! Property paths with `+` and `*` (spec F13 §4.3), maintained by the fixed-point
//! operator of [`super::super::fixpoint`].
//!
//! The path's step is a simple path, an alternative of sequences of triple patterns that
//! [`super::bgp::Bgp`] nodes match. The program's facts are `(graph, start, end)`: `end`
//! is reached from `start` by one or more steps in the graph, with the graph `UNDEF`
//! outside `GRAPH ?g`. A fact derived by the step from `start` directly records `UNDEF`,
//! and one derived from `(graph, start, z)` and a step from `z` records `z`, so the
//! records of one start form a tree of walks over the step.
//!
//! The start nodes are every node with a step when both ends are variables, and the
//! constant end otherwise: a constant object walks the step backward. Steps are probed in
//! the store's permutations at the snapshot before or after the pass's changes, and the
//! starts that reach the changed steps are found by walking the steps backward from
//! them, so no copy of the step relation is kept.
//!
//! `*` adds the zero-length rows outside the program. With two variable ends they are
//! the nodes of the active graph, each subject or object of a quad in it, and with a
//! constant end the constant itself, in the default graph and in every named graph that
//! exists, which is how the query engine evaluates them. Neither needs state: the nodes
//! and graphs that the changed quads name are checked at both snapshots.

use super::super::budget::{BudgetHandle, ScratchLease};
use super::super::fixpoint::{
    self, AnnUndo, Change, FactStore, FixedPoint, Journal, NewStore, Program, Sink,
};
use super::super::pass::{GraphSel, Pass, Which};
use super::super::persist::{Reader, Writer};
use super::super::prov::{AChanges, Ann, Atom, Provenance, Witness};
use super::super::zset::{Changes, Row};
use super::bgp::{Bgp, RPat};
use oxrdf::Term;
use rustc_hash::{FxHashMap, FxHashSet};
use sparkles_core::error::{Error, Result};
use sparkles_core::id::Id;
use std::sync::Arc;

/// One alternative of the step: a pattern node and the positions of its rows' ends.
#[derive(Clone, Debug)]
pub struct Step {
    pub bgp: Bgp,
    /// the circuit variables of the node's rows
    pub schema: Vec<u32>,
    /// the positions of the step's subject, object and graph in a row
    pub x: usize,
    pub y: usize,
    pub g: Option<usize>,
}

/// An end of the path.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum End {
    Var(u32),
    Const(Term),
}

/// The active graph of the path.
#[derive(Clone, Debug)]
pub enum Scope {
    Default,
    Graph(Term),
    /// `GRAPH ?g`, with the circuit variable of `?g`
    Var(u32),
}

/// A fact: graph, start, end.
pub type Fact = [Id; 3];

/// The walks of the step, as a program of the fixed-point operator.
#[derive(Clone, Debug)]
pub struct Closure {
    pub steps: Vec<Step>,
    /// whether a walk follows the step from subject to object
    pub forward: bool,
    /// the constant start, or `None` to start from every node
    pub start: Option<Term>,
    pub scope: Scope,
    cache: Cache,
}

/// A changed step: graph, from, to, whether it holds before and after the changes.
type Edge = (Id, Id, Id, bool, bool);

/// What a pass resolves once.
#[derive(Clone, Debug, Default)]
struct Cache {
    resolved: bool,
    rps: Vec<Vec<RPat>>,
    start: Option<Id>,
    /// the neighbours of a node at a snapshot (`true`: the new one), by walking
    /// direction (`true`: forward)
    next: FxHashMap<(bool, bool, Id, Id), Arc<[Id]>>,
    /// the changed steps
    edges: Option<Arc<[Edge]>>,
    /// the nodes that reach a node at a snapshot, the node itself among them
    reach: FxHashMap<(bool, Id, Id), Arc<[Id]>>,
    /// the approximate memory of the memos above
    bytes: u64,
}

/// Insert-only tables have no tombstones. While reserving the next
/// allocation, keep credit for the existing buckets until reserve returns.
fn reserve_set<T: Eq + std::hash::Hash>(
    set: &mut FxHashSet<T>,
    lease: &mut ScratchLease,
) -> Result<()> {
    use sparkles_budget::sizes::{table_bytes_for, table_grown};
    if set.len() == set.capacity() {
        let old = set.capacity();
        lease.try_reserve(table_bytes_for::<T>(table_grown(old, old, 1)) as u64)?;
        set.reserve(1);
        lease.release(table_bytes_for::<T>(old) as u64);
    }
    Ok(())
}

fn memoize<K: Eq + std::hash::Hash>(
    p: &mut Pass,
    table: &mut FxHashMap<K, Arc<[Id]>>,
    bytes: &mut u64,
    key: K,
    values: Vec<Id>,
) -> Result<Arc<[Id]>> {
    use sparkles_budget::sizes::{table_bytes_for, table_grown};
    let cap = table.capacity();
    let old = if cap == table.len() {
        table_bytes_for::<(K, Arc<[Id]>)>(cap)
    } else {
        0
    };
    let replacement = if cap == table.len() {
        table_bytes_for::<(K, Arc<[Id]>)>(table_grown(cap, cap, 1))
    } else {
        0
    };
    let added = (replacement + 16 + size_of_val(values.as_slice())) as u64;
    p.reserve_pass(added)?;
    let values: Arc<[Id]> = values.into();
    table.insert(key, values.clone());
    p.release_pass(old as u64);
    *bytes += added - old as u64;
    Ok(values)
}

/// The existing buffer stays charged until the replacement is installed.
fn reserve_slot<T>(v: &mut Vec<T>, lease: &mut ScratchLease) -> Result<()> {
    if v.len() == v.capacity() {
        let old = v.capacity();
        let size = size_of::<T>();
        let cap = sparkles_budget::sizes::vec_grown(old, v.len(), 1, size);
        lease.try_reserve((cap * size) as u64)?;
        v.reserve_exact(cap - old);
        lease.release((old * size) as u64);
    }
    Ok(())
}

fn side(w: Which) -> bool {
    matches!(w, Which::New)
}

impl Closure {
    pub fn new(steps: Vec<Step>, forward: bool, start: Option<Term>, scope: Scope) -> Closure {
        Closure {
            steps,
            forward,
            start,
            scope,
            cache: Cache::default(),
        }
    }

    /// Release the memos of the pass, so that they hold no memory between passes.
    pub fn end(&mut self) {
        self.cache = Cache::default();
    }

    /// Forget what the previous pass resolved.
    pub fn begin(&mut self, p: &mut Pass) {
        self.cache = Cache::default();
        self.cache.rps = self.steps.iter().map(|s| s.bgp.resolve(p)).collect();
        self.cache.start = self.start.as_ref().and_then(|t| p.constant(t));
        self.cache.resolved = true;
    }

    fn ensure(&mut self, p: &mut Pass) {
        if !self.cache.resolved {
            self.begin(p);
        }
    }

    /// The seeds of a step's probe: the walk's `from` and `to` ends and the graph.
    fn seed(&self, s: &Step, from: Option<Id>, to: Option<Id>, g: Id) -> ([(usize, Id); 3], usize) {
        let (a, b) = if self.forward { (s.x, s.y) } else { (s.y, s.x) };
        let mut seed = [(0, Id::UNDEF); 3];
        let mut n = 0;
        for pair in [
            from.map(|f| (a, f)),
            to.map(|t| (b, t)),
            s.g.filter(|_| !g.is_undef()).map(|gp| (gp, g)),
        ]
        .into_iter()
        .flatten()
        {
            seed[n] = pair;
            n += 1;
        }
        (seed, n)
    }

    /// The step's rows at `w` with the given ends, as (graph, from, to).
    fn visit_steps(
        &mut self,
        p: &mut Pass,
        w: Which,
        from: Option<Id>,
        to: Option<Id>,
        g: Id,
        mut emit: impl FnMut(Fact) -> Result<()>,
    ) -> Result<()> {
        self.ensure(p);
        for (s, rps) in self.steps.iter().zip(&self.cache.rps) {
            let (seed, n) = self.seed(s, from, to, g);
            s.bgp.visit_probe(p, rps, w, &seed[..n], |r| {
                let (a, b) = if self.forward {
                    (r[s.x], r[s.y])
                } else {
                    (r[s.y], r[s.x])
                };
                emit([s.g.map_or(Id::UNDEF, |gp| r[gp]), a, b])
            })?;
        }
        Ok(())
    }

    /// The nodes one step from `z` in graph `g` at `w`, walking forward or backward.
    fn next(&mut self, p: &mut Pass, w: Which, fwd: bool, g: Id, z: Id) -> Result<Arc<[Id]>> {
        let key = (side(w), fwd, g, z);
        if let Some(v) = self.cache.next.get(&key) {
            return Ok(v.clone());
        }
        let mut lease = p.scratch_lease();
        let mut v = Vec::new();
        self.visit_steps(p, w, fwd.then_some(z), (!fwd).then_some(z), g, |r| {
            reserve_slot(&mut v, &mut lease)?;
            v.push(if fwd { r[2] } else { r[1] });
            Ok(())
        })?;
        v.sort_unstable();
        v.dedup();
        memoize(p, &mut self.cache.next, &mut self.cache.bytes, key, v)
    }

    /// Whether a step leads from `a` to `b` in graph `g` at `w`.
    fn edge(&mut self, p: &mut Pass, w: Which, g: Id, a: Id, b: Id) -> Result<bool> {
        Ok(self.next(p, w, true, g, a)?.binary_search(&b).is_ok())
    }

    /// The smallest support of a step from `a` to `b` at `w`.
    fn support(
        &mut self,
        p: &mut Pass,
        w: Which,
        g: Id,
        a: Id,
        b: Id,
    ) -> Result<(Witness, ScratchLease)> {
        self.ensure(p);
        let mut credit = p.scratch_lease();
        let mut best: Option<Witness> = None;
        for (s, rps) in self.steps.iter().zip(&self.cache.rps) {
            let (seed, n) = self.seed(s, Some(a), Some(b), g);
            let mut scratch = p.scratch_lease();
            scratch.try_reserve((rps.len() * size_of::<Atom>()) as u64)?;
            let mut atoms = Vec::with_capacity(rps.len());
            s.bgp
                .walk_probe(p, rps, w, &seed[..n], true, &mut |_, trail| {
                    atoms.clear();
                    atoms.extend(trail.iter().map(|q| Atom::Fact(p.fact_key(q))));
                    atoms.sort_unstable();
                    atoms.dedup();
                    // Witness order is cardinality, then lexicographic atom order.
                    if best.as_ref().is_none_or(|prev| {
                        (atoms.len(), atoms.as_slice()) < (prev.len(), prev.atoms())
                    }) {
                        let old = credit.bytes();
                        credit.try_reserve(size_of_val(atoms.as_slice()) as u64)?;
                        best = Some(Witness::new(atoms.clone()));
                        credit.release(old);
                    }
                    Ok(())
                })?;
        }
        let best =
            best.ok_or_else(|| Error::Corrupt("a path's recorded step does not hold".into()))?;
        Ok((best, credit))
    }

    /// The steps the pass's changes touch, each with whether it holds before and after.
    fn edges(&mut self, p: &mut Pass) -> Result<Arc<[Edge]>> {
        self.ensure(p);
        if let Some(e) = &self.cache.edges {
            return Ok(e.clone());
        }
        let mut seen_lease = p.scratch_lease();
        let mut seen: FxHashSet<Fact> = FxHashSet::default();
        let fact_sz = std::mem::size_of::<Fact>();
        if !(p.added.is_empty() && p.removed.is_empty()) {
            for s in &mut self.steps {
                let mark = p.output_lease_mark();
                let (x, y) = if self.forward { (s.x, s.y) } else { (s.y, s.x) };
                let mut remember = |r: Row| -> Result<()> {
                    let f = [s.g.map_or(Id::UNDEF, |gp| r[gp]), r[x], r[y]];
                    if !seen.contains(&f) {
                        reserve_set(&mut seen, &mut seen_lease)?;
                        seen.insert(f);
                    }
                    Ok(())
                };
                if p.prov.is_none() {
                    let delta = s.bgp.delta(p)?;
                    let _leases = p.take_output_leases_since(mark);
                    for (r, _) in delta {
                        remember(r)?;
                    }
                } else {
                    let delta = s.bgp.delta_a(p)?;
                    let _leases = p.take_output_leases_since(mark);
                    for (r, _, _) in delta {
                        remember(r)?;
                    }
                }
            }
        }
        let mut vec_lease = p.scratch_lease();
        let seen_vec_bytes = (seen.len() as u64).saturating_mul(fact_sz as u64);
        let out_vec_bytes = (seen.len() as u64).saturating_mul(std::mem::size_of::<Edge>() as u64);
        vec_lease.try_reserve(seen_vec_bytes.saturating_add(out_vec_bytes))?;
        let mut seen_vec: Vec<Fact> = seen.into_iter().collect();
        drop(seen_lease);
        seen_vec.sort_unstable();
        let mut out = Vec::with_capacity(seen_vec.len());
        for [g, a, b] in seen_vec {
            let old = self.edge(p, Which::Old, g, a, b)?;
            let new = self.edge(p, Which::New, g, a, b)?;
            out.push((g, a, b, old, new));
        }
        let added = (16 + size_of_val(out.as_slice())) as u64;
        p.reserve_pass(added)?;
        let out: Arc<[Edge]> = out.into();
        drop(vec_lease);
        self.cache.bytes += added;
        self.cache.edges = Some(out.clone());
        Ok(out)
    }

    /// The nodes from which walks reach `z` in graph `g` at `w`, `z` among them.
    fn reaching(&mut self, p: &mut Pass, w: Which, g: Id, z: Id) -> Result<Arc<[Id]>> {
        let key = (side(w), g, z);
        if let Some(v) = self.cache.reach.get(&key) {
            return Ok(v.clone());
        }
        let mut walk_lease = p.scratch_lease();
        let mut seen: FxHashSet<Id> = FxHashSet::default();
        let mut stack: Vec<Id> = Vec::new();
        reserve_set(&mut seen, &mut walk_lease)?;
        reserve_slot(&mut stack, &mut walk_lease)?;
        seen.insert(z);
        stack.push(z);
        while let Some(x) = stack.pop() {
            p.tick()?;
            for &y in self.next(p, w, false, g, x)?.iter() {
                if !seen.contains(&y) {
                    reserve_set(&mut seen, &mut walk_lease)?;
                    reserve_slot(&mut stack, &mut walk_lease)?;
                    seen.insert(y);
                    stack.push(y);
                }
            }
        }
        drop(stack);
        walk_lease.try_reserve((seen.len() * size_of::<Id>()) as u64)?;
        let values = seen.into_iter().collect();
        memoize(p, &mut self.cache.reach, &mut self.cache.bytes, key, values)
    }

    /// The starts whose facts a step from `a` in graph `g` at `w` can extend.
    fn starts(&mut self, p: &mut Pass, w: Which, g: Id, a: Id) -> Result<Arc<[Id]>> {
        self.ensure(p);
        match self.start {
            None => self.reaching(p, w, g, a),
            Some(_) => Ok(self.cache.start.into_iter().collect::<Vec<_>>().into()),
        }
    }
}

/// Erasure leaves a vacant value in an occupied bucket until publication.
/// This makes undo allocation-free even at the hash table's growth boundary.
#[derive(Debug)]
enum RecordUndo {
    Insert(Fact),
    Replace(Fact, Id),
    Delete(Fact, Id),
}

#[derive(Debug)]
pub struct PathStore {
    inner: hashbrown::HashMap<Fact, Option<Id>, rustc_hash::FxBuildHasher>,
    deleted: usize,
    records: Option<Journal<RecordUndo>>,
    annotations: Option<AnnUndo<Fact>>,
    budget: Option<BudgetHandle>,
    base: u64,
    pass_reserved: u64,
}

impl Clone for PathStore {
    fn clone(&self) -> Self {
        Self {
            inner: self.inner.clone(),
            deleted: 0,
            records: None,
            annotations: None,
            budget: None,
            base: 0,
            pass_reserved: 0,
        }
    }
}

impl PathStore {
    fn new() -> Self {
        Self {
            inner: Default::default(),
            deleted: 0,
            records: None,
            annotations: None,
            budget: None,
            base: 0,
            pass_reserved: 0,
        }
    }

    fn attach_budget(&mut self, budget: Option<BudgetHandle>) {
        self.budget = budget;
        self.base = self.bytes();
        self.pass_reserved = 0;
    }

    fn detach_budget(&mut self) {
        self.budget = None;
        self.base = 0;
        self.pass_reserved = 0;
    }

    fn sync_store_pass(&mut self, target_bytes: u64) -> Result<()> {
        let needed = target_bytes.saturating_sub(self.base);
        if needed > self.pass_reserved {
            let delta = needed - self.pass_reserved;
            if let Some(budget) = &self.budget {
                budget.try_reserve_pass(delta)?;
            }
            self.pass_reserved = needed;
        } else if needed < self.pass_reserved {
            let excess = self.pass_reserved - needed;
            if let Some(budget) = &self.budget {
                budget.release_pass(excess);
            }
            self.pass_reserved = needed;
        }
        Ok(())
    }
}

impl FactStore<Fact, Id> for PathStore {
    type Error = Error;

    #[inline]
    fn contains(&self, f: &Fact) -> bool {
        self.record(f).is_some()
    }

    #[inline]
    fn record(&self, f: &Fact) -> Option<Id> {
        self.inner.get(f).copied().flatten()
    }

    fn len(&self) -> usize {
        self.inner.len() - self.deleted
    }

    fn for_each(&self, visit: &mut dyn FnMut(&Fact, &Id)) {
        for (f, r) in &self.inner {
            if let Some(r) = r {
                visit(f, r);
            }
        }
    }

    fn bytes(&self) -> u64 {
        self.inner.allocation_size() as u64
    }

    #[inline]
    fn insert(&mut self, f: Fact, r: Id) -> Result<bool> {
        if let Some(slot) = self.inner.get_mut(&f) {
            if slot.is_some() {
                return Ok(false);
            }
            // A one-step pass only deletes after all insertions.
            return Err(Error::Corrupt("path insertion after deletion".into()));
        }
        if let Some(log) = &mut self.records {
            log.prepare(0)?;
        }
        let grow = self.inner.len() == self.inner.capacity();
        if grow {
            let extra = super::replacement_bytes::<(Fact, Option<Id>)>(
                self.inner.capacity(),
                self.inner.allocation_size(),
            );
            self.sync_store_pass(self.bytes().saturating_add(extra as u64))?;
        }
        self.inner.insert(f, Some(r));
        if let Some(log) = &mut self.records {
            log.entries.push(RecordUndo::Insert(f));
        }
        if grow {
            self.sync_store_pass(self.bytes())?;
        }
        Ok(true)
    }

    fn set_record(&mut self, f: Fact, r: Id) -> Result<()> {
        let Some(old) = self.inner.get_mut(&f).and_then(Option::as_mut) else {
            return self.insert(f, r).map(|_| ());
        };
        if *old != r {
            if let Some(log) = &mut self.records {
                log.prepare(0)?;
                log.entries.push(RecordUndo::Replace(f, *old));
            }
            *old = r;
        }
        Ok(())
    }

    fn remove(&mut self, f: &Fact) -> Result<bool> {
        let Some(log) = &mut self.records else {
            return Ok(self.inner.remove(f).is_some());
        };
        let Some(slot @ Some(_)) = self.inner.get_mut(f) else {
            return Ok(false);
        };
        log.prepare(0)?;
        log.entries
            .push(RecordUndo::Delete(*f, slot.take().unwrap()));
        self.deleted += 1;
        Ok(true)
    }

    fn clear(&mut self) -> Result<()> {
        self.inner = Default::default();
        self.deleted = 0;
        self.records = None;
        self.annotations = None;
        Ok(())
    }

    fn reserve(&self, bytes: u64) -> Result<()> {
        if let Some(budget) = &self.budget {
            budget.try_reserve_scratch(bytes)?;
        }
        Ok(())
    }

    fn release(&self, bytes: u64) {
        if let Some(budget) = &self.budget {
            budget.release_scratch(bytes);
        }
    }

    fn reserve_pass(&self, bytes: u64) -> Result<()> {
        if let Some(budget) = &self.budget {
            budget.try_reserve_pass(bytes)?;
        }
        Ok(())
    }

    fn release_pass(&self, bytes: u64) {
        if let Some(budget) = &self.budget {
            budget.release_pass(bytes);
        }
    }
}

impl NewStore for Closure {
    fn new_store(&self) -> PathStore {
        PathStore::new()
    }
}

impl Program for Closure {
    type Fact = Fact;
    type Record = Id;
    type Cx<'c> = Pass<'c>;
    type Error = Error;
    type Store = PathStore;

    fn premises(&self, f: &Fact, r: &Id, out: &mut Sink<'_, Fact, Error>) -> Result<()> {
        if !r.is_undef() {
            out.push([f[0], f[1], *r])?;
        }
        Ok(())
    }

    fn axioms(
        &mut self,
        p: &mut Pass,
        _store: &PathStore,
        out: &mut Sink<'_, (Fact, Id), Error>,
    ) -> Result<()> {
        self.ensure(p);
        match self.start {
            Some(_) => {
                if let Some(s) = self.cache.start {
                    self.visit_steps(p, Which::New, Some(s), None, Id::UNDEF, |f| {
                        out.push((f, Id::UNDEF))
                    })?;
                }
            }
            None => {
                for i in 0..self.steps.len() {
                    let s = &self.steps[i];
                    let mark = p.output_lease_mark();
                    let rows = p.evaluate(&s.bgp.source, &s.schema, None)?;
                    let rows_leases = p.take_output_leases_since(mark);
                    for (r, _) in rows {
                        let (a, b) = if self.forward {
                            (r[s.x], r[s.y])
                        } else {
                            (r[s.y], r[s.x])
                        };
                        if a.is_undef() || b.is_undef() {
                            continue;
                        }
                        let g = s.g.map_or(Id::UNDEF, |gp| r[gp]);
                        out.push(([g, a, b], Id::UNDEF))?;
                    }
                    drop(rows_leases);
                }
            }
        }
        Ok(())
    }

    fn consequences(
        &mut self,
        p: &mut Pass,
        _store: &PathStore,
        w: Which,
        f: &Fact,
        _held: &dyn Fn(&Fact) -> bool,
        out: &mut Sink<'_, (Fact, Id), Error>,
    ) -> Result<()> {
        let [g, s, y] = *f;
        for &b in self.next(p, w, true, g, y)?.iter() {
            out.push(([g, s, b], y))?;
        }
        Ok(())
    }

    fn prove(
        &mut self,
        p: &mut Pass,
        _store: &PathStore,
        f: &Fact,
        held: &dyn Fn(&Fact) -> bool,
    ) -> Result<Option<Id>> {
        let [g, s, y] = *f;
        if self.edge(p, Which::New, g, s, y)? {
            return Ok(Some(Id::UNDEF));
        }
        for &z in self.next(p, Which::New, false, g, y)?.iter() {
            if held(&[g, s, z]) {
                return Ok(Some(z));
            }
        }
        Ok(None)
    }

    fn broken(
        &mut self,
        p: &mut Pass,
        _store: &PathStore,
        recorded: &dyn Fn(&Fact) -> Option<Id>,
        out: &mut Sink<'_, Fact, Error>,
    ) -> Result<()> {
        for &(g, a, b, old, new) in self.edges(p)?.iter() {
            if !old || new {
                continue;
            }
            for &s in self.starts(p, Which::Old, g, a)?.iter() {
                let f = [g, s, b];
                match recorded(&f) {
                    Some(r) if r.is_undef() && s == a => out.push(f)?,
                    Some(r) if r == a => out.push(f)?,
                    _ => {}
                }
            }
        }
        Ok(())
    }

    fn added(
        &mut self,
        p: &mut Pass,
        _store: &PathStore,
        held: &dyn Fn(&Fact) -> bool,
        out: &mut Sink<'_, (Fact, Id), Error>,
    ) -> Result<()> {
        for &(g, a, b, old, new) in self.edges(p)?.iter() {
            if old || !new {
                continue;
            }
            for &s in self.starts(p, Which::New, g, a)?.iter() {
                if s == a {
                    out.push(([g, s, b], Id::UNDEF))?;
                } else if held(&[g, s, a]) {
                    out.push(([g, s, b], a))?;
                }
            }
        }
        Ok(())
    }

    fn moved(
        &mut self,
        p: &mut Pass,
        _store: &PathStore,
        recorded: &dyn Fn(&Fact) -> Option<Id>,
        out: &mut Sink<'_, Fact, Error>,
    ) -> Result<()> {
        if matches!(p.prov, Provenance::Count) {
            return Ok(());
        }
        for &(g, a, b, old, new) in self.edges(p)?.iter() {
            if !(old && new) {
                continue;
            }
            if self.support(p, Which::Old, g, a, b)?.0 == self.support(p, Which::New, g, a, b)?.0 {
                continue;
            }
            for &s in self.starts(p, Which::New, g, a)?.iter() {
                let f = [g, s, b];
                match recorded(&f) {
                    Some(r) if r.is_undef() && s == a => out.push(f)?,
                    Some(r) if r == a => out.push(f)?,
                    _ => {}
                }
            }
        }
        Ok(())
    }

    fn annotate(
        &mut self,
        p: &mut Pass,
        _store: &PathStore,
        mode: Provenance,
        f: &Fact,
        r: &Id,
        premises: &[&Ann],
    ) -> Result<Ann> {
        if matches!(mode, Provenance::Count | Provenance::None) {
            return Ok(Ann::derivation(mode, Vec::new()));
        }
        let [g, s, y] = *f;
        let from = if r.is_undef() { s } else { *r };
        let (w, _lease) = self.support(p, Which::New, g, from, y)?;
        let mut atoms: Vec<Atom> = w.atoms().to_vec();
        for a in premises {
            atoms.extend(fixpoint::atoms_of(a));
        }
        Ok(Ann::derivation(mode, atoms))
    }

    fn tick(&mut self, p: &mut Pass) -> Result<()> {
        p.tick()
    }

    fn save(&self, w: &mut Writer, f: &Fact, r: &Id) -> Result<()> {
        for &i in f {
            w.id(i)?;
        }
        w.id(*r)
    }

    fn load(&self, r: &mut Reader) -> Result<(Fact, Id)> {
        let f = [r.id()?, r.id()?, r.id()?];
        let rec = r.id()?;
        if f[1].is_undef() || f[2].is_undef() {
            return Err(Error::Corrupt(
                "a path's state holds a fact without ends".into(),
            ));
        }
        Ok((f, rec))
    }

    fn scratch_bytes(&self) -> u64 {
        self.cache.bytes
    }
}

/// A path with `+` or `*` between two ends.
#[derive(Clone, Debug)]
pub struct PathOp {
    pub fixed: FixedPoint<Closure>,
    pub subj: End,
    pub obj: End,
    /// `*`: the zero-length rows besides the walks
    pub zero: bool,
    /// the path's text, for EXPLAIN
    pub text: String,
    prov: Provenance,
}

impl PathOp {
    pub fn new(closure: Closure, subj: End, obj: End, zero: bool, text: String) -> PathOp {
        PathOp {
            fixed: FixedPoint::new(closure),
            subj,
            obj,
            zero,
            text,
            prov: Provenance::None,
        }
    }

    pub fn enable_prov(&mut self, mode: Provenance) {
        self.prov = mode;
        self.fixed.set_provenance(mode);
    }

    fn scope(&self) -> &Scope {
        &self.fixed.program.scope
    }

    /// The row of a walk from `subj` to `obj` in graph `g`, or `None` when the path's
    /// ends exclude it.
    fn row(&self, schema: &[u32], ends: &Ends, g: Id, subj: Id, obj: Id) -> Option<Row> {
        if let End::Const(_) = &self.obj
            && Some(obj) != ends.obj
        {
            return None;
        }
        if let End::Const(_) = &self.subj
            && Some(subj) != ends.subj
        {
            return None;
        }
        if let (End::Var(a), End::Var(b)) = (&self.subj, &self.obj)
            && a == b
            && subj != obj
        {
            return None;
        }
        Some(
            schema
                .iter()
                .map(|v| {
                    if End::Var(*v) == self.subj {
                        subj
                    } else if End::Var(*v) == self.obj {
                        obj
                    } else {
                        g
                    }
                })
                .collect(),
        )
    }

    /// The row of a fact, when the path's ends keep it and a zero-length row does not
    /// already stand for it.
    fn fact_row(&self, schema: &[u32], ends: &Ends, f: &Fact) -> Option<Row> {
        let [g, s, y] = *f;
        if self.zero && s == y {
            return None;
        }
        let (a, b) = if self.fixed.program.forward {
            (s, y)
        } else {
            (y, s)
        };
        self.row(schema, ends, g, a, b)
    }

    fn ends(&self, p: &mut Pass) -> Ends {
        let id = |e: &End, p: &mut Pass| match e {
            End::Var(_) => None,
            End::Const(t) => Some(p.constant(t).unwrap_or_else(|| p.intern(t))),
        };
        Ends {
            subj: id(&self.subj, p),
            obj: id(&self.obj, p),
        }
    }

    fn rows_of(
        &self,
        p: &Pass,
        schema: &[u32],
        ends: &Ends,
        ch: Vec<Change<Fact>>,
        ann_bytes: &mut u64,
        out_lease: &mut ScratchLease,
    ) -> Result<AChanges> {
        let mut out = AChanges::new();
        for c in ch {
            let Some(r) = self.fact_row(schema, ends, &c.fact) else {
                continue;
            };
            let a = c.ann.unwrap_or(Ann::Count(c.weight));
            p.preadmit_achanges_push(&out, schema.len(), ann_bytes, a.bytes(), out_lease)?;
            out.push((r, c.weight, a));
        }
        Ok(out)
    }

    pub fn init(&mut self, p: &mut Pass, schema: &[u32]) -> Result<Changes> {
        let mark = p.output_lease_mark();
        let raw = self.init_a(p, schema)?;
        let raw_leases = p.take_output_leases_since(mark);
        let out: Changes = raw.into_iter().map(|(r, w, _)| (r, w)).collect();
        for lease in raw_leases {
            p.push_output_lease(lease);
        }
        Ok(out)
    }

    pub fn delta(&mut self, p: &mut Pass, schema: &[u32]) -> Result<Changes> {
        let mark = p.output_lease_mark();
        let raw = self.delta_a(p, schema)?;
        let raw_leases = p.take_output_leases_since(mark);
        let out: Changes = raw
            .into_iter()
            .filter(|(_, w, _)| *w != 0)
            .map(|(r, w, _)| (r, w))
            .collect();
        for lease in raw_leases {
            p.push_output_lease(lease);
        }
        Ok(out)
    }

    pub fn init_a(&mut self, p: &mut Pass, schema: &[u32]) -> Result<AChanges> {
        self.fixed.program.begin(p);
        self.fixed.store_mut().attach_budget(p.budget_handle());
        let out = self.init_rows(p, schema);
        self.fixed.store_mut().detach_budget();
        // the memos of the pass are released whether it succeeded or not
        let cache_bytes = self.fixed.program.cache.bytes;
        self.fixed.program.end();
        p.release_pass(cache_bytes);
        out
    }

    fn init_rows(&mut self, p: &mut Pass, schema: &[u32]) -> Result<AChanges> {
        let ends = self.ends(p);
        let mut out_lease = p.scratch_lease();
        let mut ann_bytes = 0u64;
        let mut out = if p.log_paths {
            // A window refill runs after its input delta. Read the updated
            // closure without rebuilding it and destroying its undo log.
            let mut rows = AChanges::new();
            for (fact, record) in &self.fixed.store().inner {
                p.tick()?;
                if record.is_none() {
                    continue;
                }
                let Some(row) = self.fact_row(schema, &ends, fact) else {
                    continue;
                };
                let a = self.fixed.annotation(fact);
                p.preadmit_achanges_push(
                    &rows,
                    schema.len(),
                    &mut ann_bytes,
                    a.map_or(8, Ann::bytes),
                    &mut out_lease,
                )?;
                rows.push((row, 1, a.cloned().unwrap_or(Ann::Count(1))));
            }
            rows
        } else {
            let (ch, ch_bytes) = self.fixed.build_charged(p, p.max_memory_bytes)?;
            let _ch_lease = ScratchLease::from_reserved(p.budget_handle(), ch_bytes);
            self.rows_of(p, schema, &ends, ch, &mut ann_bytes, &mut out_lease)?
        };
        if self.zero {
            self.zero_build(p, schema, &ends, &mut out, &mut ann_bytes, &mut out_lease)?;
        }
        p.push_output_lease(out_lease);
        Ok(out)
    }

    pub(super) fn depends_on_default_existence(&self) -> bool {
        self.zero && self.fixed.program.start.is_some() && matches!(self.scope(), Scope::Default)
    }

    pub fn delta_a(&mut self, p: &mut Pass, schema: &[u32]) -> Result<AChanges> {
        if p.added.is_empty()
            && p.removed.is_empty()
            && !(p.new.union_default_graph && self.depends_on_default_existence())
        {
            return Ok(Vec::new());
        }
        self.fixed.program.begin(p);
        self.fixed.store_mut().attach_budget(p.budget_handle());
        let out = self.delta_rows(p, schema);
        self.fixed.store_mut().detach_budget();
        let cache_bytes = self.fixed.program.cache.bytes;
        self.fixed.program.end();
        p.release_pass(cache_bytes);
        out
    }

    fn delta_rows(&mut self, p: &mut Pass, schema: &[u32]) -> Result<AChanges> {
        let ends = self.ends(p);
        let max = p.max_memory_bytes;
        let (ch, ch_bytes) = if p.log_paths {
            p.paths_logged = true;
            let store = self.fixed.store_mut();
            debug_assert!(store.records.is_none());
            store.records = Some(Journal::new(p.scratch_lease()));
            let mut annotations = Journal::new(p.scratch_lease());
            let result = self.fixed.advance_logged(p, max, &mut annotations);
            self.fixed.store_mut().annotations = Some(annotations);
            result?
        } else {
            self.fixed.advance_charged(p, max)?
        };
        let ch_lease = ScratchLease::from_reserved(p.budget_handle(), ch_bytes);
        let mut out_lease = p.scratch_lease();
        let mut ann_bytes = 0u64;
        let mut out = self.rows_of(p, schema, &ends, ch, &mut ann_bytes, &mut out_lease)?;
        drop(ch_lease);
        if self.zero {
            self.zero_delta(p, schema, &ends, &mut out, &mut ann_bytes, &mut out_lease)?;
        }
        p.push_output_lease(out_lease);
        Ok(out)
    }

    /// Resolve a pass only after all siblings, result and publication succeed.
    pub(crate) fn finish_delta(&mut self, commit: bool, budget: &BudgetHandle) {
        let Some(mut records) = self.fixed.store_mut().records.take() else {
            return;
        };
        if let Some(mut log) = self.fixed.store_mut().annotations.take()
            && !commit
        {
            log.cover_rollback(budget);
            self.fixed.rollback_annotations(log);
        }
        while let Some(entry) = records.entries.pop() {
            let store = self.fixed.store_mut();
            match (commit, entry) {
                (true, RecordUndo::Delete(f, _)) => {
                    store.inner.remove(&f);
                    self.fixed.drop_ann(&f);
                }
                (false, RecordUndo::Delete(f, r) | RecordUndo::Replace(f, r)) => {
                    *store.inner.get_mut(&f).expect("journaled fact") = Some(r);
                }
                (false, RecordUndo::Insert(f)) => {
                    store.inner.remove(&f);
                }
                _ => {}
            }
        }
        self.fixed.store_mut().deleted = 0;
    }

    /// The graph selector of the active graph `g` (`UNDEF` outside `GRAPH ?g`).
    fn sel(&self, p: &Pass, g: Id) -> Option<GraphSel> {
        match self.scope() {
            Scope::Default if p.new.union_default_graph => Some(GraphSel::Named),
            Scope::Default => Some(GraphSel::Default),
            Scope::Graph(t) => p.constant(t).map(GraphSel::Exact),
            Scope::Var(_) => Some(GraphSel::Exact(g)),
        }
    }

    /// Whether quad `q` is in the active graph, and the graph it stands for.
    fn in_scope(&self, p: &Pass, q: &[Id; 4]) -> Option<Id> {
        let named = q[3] != Id::DEFAULT_GRAPH;
        match self.scope() {
            Scope::Default if p.new.union_default_graph => named.then_some(Id::UNDEF),
            Scope::Default => (!named).then_some(Id::UNDEF),
            Scope::Graph(t) => (p.constant(t) == Some(q[3])).then_some(Id::UNDEF),
            Scope::Var(_) => named.then_some(q[3]),
        }
    }

    /// The quads of `w` in graph `g` with `n` as subject or object, visiting each until
    /// `f` returns `false`.
    fn node_quads(
        &self,
        p: &Pass,
        w: Which,
        g: Id,
        n: Id,
        f: &mut dyn FnMut([Id; 4]) -> bool,
    ) -> Result<()> {
        let Some(sel) = self.sel(p, g) else {
            return Ok(());
        };
        let mut go = true;
        p.scan(w, Some(n), None, None, sel, &mut |q| {
            go = f(q);
            Ok(go)
        })?;
        if go {
            p.scan(w, None, None, Some(n), sel, &mut |q| Ok(f(q)))?;
        }
        Ok(())
    }

    fn is_node(&self, p: &Pass, w: Which, g: Id, n: Id) -> Result<bool> {
        let mut found = false;
        self.node_quads(p, w, g, n, &mut |_| {
            found = true;
            false
        })?;
        Ok(found)
    }

    /// Whether the active graph `g` exists for the circuit's reader at `w`, as the query
    /// engine decides it for a zero-length path from a constant end. A named graph
    /// exists while it holds a quad the reader may read, so a graph whose triples a
    /// protection hides does not. The default graph exists when the reader may read it,
    /// and the union default graph unless some named graph holds a quad and the reader
    /// may read none of those that do.
    fn graph_exists(&self, p: &Pass, w: Which, g: Id) -> Result<bool> {
        let snap = p.snap(w);
        let access = p.access.as_ref().filter(|a| !a.reads_all());
        let readable = |g: Id| access.is_none_or(|a| a.readable_id(snap, g));
        // the visible quads only: a scan skips the quads that protections hide
        let holds = |g: Id| -> Result<bool> {
            let mut found = false;
            p.scan(w, None, None, None, GraphSel::Exact(g), &mut |_| {
                found = true;
                Ok(false)
            })?;
            Ok(found)
        };
        match self.scope() {
            Scope::Default => {
                let Some(a) = access else {
                    return Ok(true);
                };
                if !p.new.union_default_graph {
                    return Ok(a.read.default_graph());
                }
                let graphs = snap.graph_ids()?;
                let seen = graphs.iter().filter(|&&g| a.readable_id(snap, g)).count();
                Ok(seen == graphs.len() || seen > 0)
            }
            Scope::Graph(t) => match p.constant(t) {
                Some(id) => Ok(readable(id) && holds(id)?),
                None => Ok(false),
            },
            Scope::Var(_) => Ok(readable(g) && holds(g)?),
        }
    }

    /// The annotation of the zero-length row of node `n` in graph `g` at `w`: with a
    /// constant end it is no atom in the default graph and unknown in a named one, which
    /// holds while the graph exists; otherwise the quad with the smallest key that makes
    /// `n` a node of the graph.
    fn zero_ann(&self, p: &mut Pass, w: Which, g: Id, n: Id) -> Result<Ann> {
        let mode = p.prov;
        if self.fixed.program.start.is_some() {
            return Ok(match self.scope() {
                Scope::Default => Ann::one(mode),
                _ => Ann::unknown(mode, 1),
            });
        }
        if matches!(mode, Provenance::Count | Provenance::None) {
            return Ok(Ann::one(mode));
        }
        // Compare on the scan, keeping only the winning named-graph quad.
        let mut best = None;
        self.node_quads(p, w, g, n, &mut |q| {
            let candidate = (p.fact_key_of(&q), q);
            if best.is_none_or(|prev| candidate < prev) {
                best = Some(candidate);
            }
            true
        })?;
        let Some((_, q)) = best else {
            return Err(Error::Corrupt(
                "a zero-length path row's node is in no quad".into(),
            ));
        };
        Ok(p.fact_ann(&[q]))
    }

    fn zero_row(&self, schema: &[u32], ends: &Ends, g: Id, n: Id) -> Option<Row> {
        // a constant end walks to itself; two constant ends match when they are equal
        if let (End::Const(a), End::Const(b)) = (&self.subj, &self.obj)
            && a != b
        {
            return None;
        }
        let n = match (&ends.subj, &ends.obj) {
            (Some(s), _) => *s,
            (None, Some(o)) => *o,
            _ => n,
        };
        self.row(
            schema,
            &Ends {
                subj: ends.subj.map(|_| n),
                obj: ends.obj.map(|_| n),
            },
            g,
            n,
            n,
        )
    }

    fn zero_build(
        &self,
        p: &mut Pass,
        schema: &[u32],
        ends: &Ends,
        out: &mut AChanges,
        ann_bytes: &mut u64,
        out_lease: &mut ScratchLease,
    ) -> Result<()> {
        let key_sz = std::mem::size_of::<(Id, Id)>();
        let mut keys_lease = p.scratch_lease();
        let mut keys: Vec<(Id, Id)> = Vec::new();
        if self.fixed.program.start.is_some() {
            for g in self.graphs(p)? {
                let next_cap =
                    sparkles_budget::sizes::vec_grown(keys.capacity(), keys.len(), 1, key_sz);
                let need = (next_cap as u64).saturating_mul(key_sz as u64);
                if need > keys_lease.bytes() {
                    keys_lease.try_set(need)?;
                }
                keys.push((g, Id::UNDEF));
            }
        } else {
            let mut seen_lease = p.scratch_lease();
            let mut seen: FxHashSet<(Id, Id)> = FxHashSet::default();
            let sel = match self.scope() {
                Scope::Default if p.new.union_default_graph => Some(GraphSel::Named),
                Scope::Default => Some(GraphSel::Default),
                Scope::Graph(t) => p.constant(t).map(GraphSel::Exact),
                Scope::Var(_) => Some(GraphSel::Named),
            };
            if let Some(sel) = sel {
                let var = matches!(self.scope(), Scope::Var(_));
                p.scan(Which::New, None, None, None, sel, &mut |q| {
                    let g = if var { q[3] } else { Id::UNDEF };
                    for item in [(g, q[0]), (g, q[2])] {
                        if !seen.contains(&item) {
                            let next_cap =
                                sparkles_budget::sizes::table_grown(seen.capacity(), seen.len(), 1);
                            let need = sparkles_budget::sizes::table_bytes(next_cap, key_sz) as u64;
                            if need > seen_lease.bytes() {
                                seen_lease.try_set(need)?;
                            }
                            seen.insert(item);
                        }
                    }
                    Ok(true)
                })?;
            }
            keys_lease.try_reserve((seen.len() as u64).saturating_mul(key_sz as u64))?;
            keys = seen.into_iter().collect();
            drop(seen_lease);
            keys.sort_unstable();
        }
        for (g, n) in keys {
            p.tick()?;
            let Some(r) = self.zero_row(schema, ends, g, n) else {
                continue;
            };
            let a = self.zero_ann(p, Which::New, g, n)?;
            p.preadmit_achanges_push(out, schema.len(), ann_bytes, a.bytes(), out_lease)?;
            out.push((r, 1, a));
        }
        drop(keys_lease);
        Ok(())
    }

    /// The active graphs with a quad at the new snapshot, for a constant end.
    fn graphs(&self, p: &Pass) -> Result<Vec<Id>> {
        Ok(match self.scope() {
            Scope::Default => {
                if self.graph_exists(p, Which::New, Id::UNDEF)? {
                    vec![Id::UNDEF]
                } else {
                    vec![]
                }
            }
            Scope::Graph(_) => {
                if self.graph_exists(p, Which::New, Id::UNDEF)? {
                    vec![Id::UNDEF]
                } else {
                    vec![]
                }
            }
            Scope::Var(_) => {
                let mut out = Vec::new();
                for g in p.new.graph_ids()? {
                    if self.graph_exists(p, Which::New, g)? {
                        out.push(g);
                    }
                }
                out
            }
        })
    }

    fn zero_delta(
        &self,
        p: &mut Pass,
        schema: &[u32],
        ends: &Ends,
        out: &mut AChanges,
        ann_bytes: &mut u64,
        out_lease: &mut ScratchLease,
    ) -> Result<()> {
        let constant = self.fixed.program.start.is_some();
        // the default graph's existence changes only with the named graphs of the union
        if constant && matches!(self.scope(), Scope::Default) && !p.new.union_default_graph {
            return Ok(());
        }
        let key_sz = std::mem::size_of::<(Id, Id)>();
        let mut keys_lease = p.scratch_lease();
        // The union has a single existence bit even when no visible edge
        // changed. Compare the snapshots without passing hidden quads.
        let keys = if self.depends_on_default_existence() {
            keys_lease.try_reserve(key_sz as u64)?;
            vec![(Id::UNDEF, Id::UNDEF)]
        } else {
            let mut seen_lease = p.scratch_lease();
            let mut seen: FxHashSet<(Id, Id)> = FxHashSet::default();
            for q in p.added.iter().chain(p.removed.iter()) {
                let Some(g) = self.in_scope(p, q) else {
                    continue;
                };
                let mut insert_key = |item: (Id, Id)| -> Result<()> {
                    if !seen.contains(&item) {
                        let next_cap =
                            sparkles_budget::sizes::table_grown(seen.capacity(), seen.len(), 1);
                        let need = sparkles_budget::sizes::table_bytes(next_cap, key_sz) as u64;
                        if need > seen_lease.bytes() {
                            seen_lease.try_set(need)?;
                        }
                        seen.insert(item);
                    }
                    Ok(())
                };
                if constant {
                    insert_key((g, Id::UNDEF))?;
                } else {
                    insert_key((g, q[0]))?;
                    insert_key((g, q[2]))?;
                }
            }
            keys_lease.try_reserve((seen.len() as u64).saturating_mul(key_sz as u64))?;
            let mut keys: Vec<(Id, Id)> = seen.into_iter().collect();
            drop(seen_lease);
            keys.sort_unstable();
            keys
        };
        let annotated = !p.prov.is_none();
        for (g, n) in keys {
            p.tick()?;
            let (old, new) = if constant {
                (
                    self.graph_exists(p, Which::Old, g)?,
                    self.graph_exists(p, Which::New, g)?,
                )
            } else {
                (
                    self.is_node(p, Which::Old, g, n)?,
                    self.is_node(p, Which::New, g, n)?,
                )
            };
            let Some(r) = self.zero_row(schema, ends, g, n) else {
                continue;
            };
            match (old, new) {
                (false, true) => {
                    let a = self.zero_ann(p, Which::New, g, n)?;
                    p.preadmit_achanges_push(out, schema.len(), ann_bytes, a.bytes(), out_lease)?;
                    out.push((r, 1, a));
                }
                (true, false) => {
                    let a = self.zero_ann(p, Which::Old, g, n)?.scaled(-1);
                    p.preadmit_achanges_push(out, schema.len(), ann_bytes, a.bytes(), out_lease)?;
                    out.push((r, -1, a));
                }
                (true, true) if annotated && !constant => {
                    let a = self.zero_ann(p, Which::Old, g, n)?;
                    let b = self.zero_ann(p, Which::New, g, n)?;
                    if a != b {
                        let d = b.sub(&a);
                        p.preadmit_achanges_push(
                            out,
                            schema.len(),
                            ann_bytes,
                            d.bytes(),
                            out_lease,
                        )?;
                        out.push((r, 0, d));
                    }
                }
                _ => {}
            }
        }
        drop(keys_lease);
        Ok(())
    }

    pub fn bytes(&self) -> u64 {
        self.fixed.bytes()
    }

    pub fn clear(&mut self) {
        self.fixed.clear_state();
        *self.fixed.store_mut() = PathStore::new();
        self.fixed.program.end();
    }

    pub fn save(&self, w: &mut Writer) -> Result<()> {
        self.fixed.save(w)
    }

    pub fn load(&mut self, r: &mut Reader) -> Result<()> {
        self.fixed.store_mut().attach_budget(r.budget_handle());
        let res = self.fixed.load(r);
        self.fixed.store_mut().detach_budget();
        res
    }

    pub fn describe(&self) -> String {
        self.text.clone()
    }

    /// The step's patterns, for resolving fact keys.
    pub fn bgps(&self) -> impl Iterator<Item = &Bgp> + '_ {
        self.fixed.program.steps.iter().map(|s| &s.bgp)
    }
}

/// The ids of the path's constant ends at a pass.
struct Ends {
    subj: Option<Id>,
    obj: Option<Id>,
}

#[test]
fn record_log_refuses_overlap_before_writing_and_rolls_back_without_headroom() {
    let mut op = PathOp::new(
        Closure::new(Vec::new(), true, None, Scope::Default),
        End::Var(0),
        End::Var(1),
        false,
        String::new(),
    );
    let budget = crate::budget::ViewBudget::new(None, None);
    let store = op.fixed.store_mut();
    let fact = |i| [Id::UNDEF, Id(1), Id(i)];
    for i in 2..=6 {
        store.insert(fact(i), Id::UNDEF).unwrap();
    }
    let size = store.bytes();
    budget.try_set_state(size).unwrap();
    store.attach_budget(Some(budget.handle()));
    store.records = Some(Journal::new(budget.scratch_lease()));
    store.insert(fact(7), Id(2)).unwrap();
    store.set_record(fact(2), Id(3)).unwrap();
    store.remove(&fact(3)).unwrap();
    store.remove(&fact(4)).unwrap();
    let entry = size_of::<RecordUndo>() as u64;
    let limit = size + 12 * entry - 1;
    budget.set_local_limit(Some(limit));
    assert!(matches!(
        store.remove(&fact(5)),
        Err(Error::BudgetExceeded(_))
    ));
    assert!(store.contains(&fact(5)));
    assert_eq!(store.records.as_ref().unwrap().entries.len(), 4);
    store.detach_budget();
    budget.set_local_limit(Some(size));
    op.finish_delta(false, &budget.handle());
    assert_eq!(op.fixed.len(), 5);
    for i in 2..=6 {
        assert_eq!(op.fixed.record(&fact(i)), Some(Id::UNDEF));
    }
    assert_eq!(op.bytes(), size);
    budget.set_local_limit(Some(limit));
    assert_eq!(budget.handle().remaining_local(), Some(limit - size));
}

#[test]
fn closure_growth_admits_the_old_and_new_tables_together() {
    let mut store = PathStore::new();
    for i in 1..=3 {
        store.insert([Id(i); 3], Id::UNDEF).unwrap();
    }
    let old = store.bytes();
    let next =
        super::replacement_bytes::<(Fact, Option<Id>)>(store.inner.capacity(), old as usize) as u64;
    let budget = crate::budget::ViewBudget::new(Some(old + next - 1), None);
    budget.try_set_state(old).unwrap();
    store.attach_budget(Some(budget.handle()));
    assert!(matches!(
        store.insert([Id(4); 3], Id::UNDEF),
        Err(Error::BudgetExceeded(_))
    ));
    assert_eq!(store.bytes(), old);
    assert_eq!(store.len(), 3);
    budget.set_local_limit(Some(old + next));
    assert!(store.insert([Id(4); 3], Id::UNDEF).unwrap());
    assert_eq!(store.bytes(), next);
    assert_eq!(budget.handle().remaining_local(), Some(old));
}
