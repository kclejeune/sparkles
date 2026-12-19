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
    self, Change, FactStore, FixedPoint, HashStore, NewStore, Program, Sink,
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

/// The approximate memory of a memo entry: its key, its slot and a list of `n` ids.
fn memo_bytes(n: usize) -> u64 {
    32 + 16 + 16 + 8 * n as u64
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
    fn seed(&self, s: &Step, from: Option<Id>, to: Option<Id>, g: Id) -> Vec<(usize, Id)> {
        let (a, b) = if self.forward { (s.x, s.y) } else { (s.y, s.x) };
        let mut seed = Vec::with_capacity(3);
        if let Some(f) = from {
            seed.push((a, f));
        }
        if let Some(t) = to {
            seed.push((b, t));
        }
        if let Some(gp) = s.g
            && !g.is_undef()
        {
            seed.push((gp, g));
        }
        seed
    }

    /// The step's rows at `w` with the given ends, as (graph, from, to).
    fn rows(
        &mut self,
        p: &mut Pass,
        w: Which,
        from: Option<Id>,
        to: Option<Id>,
        g: Id,
    ) -> Result<(Vec<Fact>, ScratchLease)> {
        self.ensure(p);
        let mut out_lease = p.scratch_lease();
        let mut out = Vec::new();
        for (i, s) in self.steps.iter().enumerate() {
            let seed = self.seed(s, from, to, g);
            let (probed, probe_lease) =
                s.bgp.probe_with_charged(p, &self.cache.rps[i], w, &seed)?;
            for (r, _) in probed {
                let (a, b) = if self.forward {
                    (r[s.x], r[s.y])
                } else {
                    (r[s.y], r[s.x])
                };
                let gg = s.g.map_or(Id::UNDEF, |gp| r[gp]);
                let next_cap = sparkles_budget::sizes::vec_grown(
                    out.capacity(),
                    out.len(),
                    1,
                    std::mem::size_of::<Fact>(),
                );
                let need = (next_cap as u64) * std::mem::size_of::<Fact>() as u64;
                if need > out_lease.bytes() {
                    out_lease.try_set(need)?;
                }
                out.push([gg, a, b]);
            }
            drop(probe_lease);
        }
        Ok((out, out_lease))
    }

    /// The nodes one step from `z` in graph `g` at `w`, walking forward or backward.
    fn next(&mut self, p: &mut Pass, w: Which, fwd: bool, g: Id, z: Id) -> Result<Arc<[Id]>> {
        let key = (side(w), fwd, g, z);
        if let Some(v) = self.cache.next.get(&key) {
            return Ok(v.clone());
        }
        let (rows, rows_lease) = if fwd {
            self.rows(p, w, Some(z), None, g)?
        } else {
            self.rows(p, w, None, Some(z), g)?
        };
        let mut v_lease = p.scratch_lease();
        v_lease.try_reserve((rows.len() as u64) * std::mem::size_of::<Id>() as u64)?;
        let mut v: Vec<Id> = rows
            .into_iter()
            .map(|r| if fwd { r[2] } else { r[1] })
            .collect();
        drop(rows_lease);
        v.sort_unstable();
        v.dedup();
        let added = memo_bytes(v.len());
        p.reserve_pass(added)?;
        let v: Arc<[Id]> = v.into();
        drop(v_lease);
        self.cache.bytes += added;
        self.cache.next.insert(key, v.clone());
        Ok(v)
    }

    /// Whether a step leads from `a` to `b` in graph `g` at `w`.
    fn edge(&mut self, p: &mut Pass, w: Which, g: Id, a: Id, b: Id) -> Result<bool> {
        Ok(self.next(p, w, true, g, a)?.binary_search(&b).is_ok())
    }

    /// The smallest support of a step from `a` to `b` at `w`.
    fn support(&mut self, p: &mut Pass, w: Which, g: Id, a: Id, b: Id) -> Result<Witness> {
        self.ensure(p);
        let saved = p.prov;
        p.prov = Provenance::why();
        let mut best: Option<Witness> = None;
        let mut err = None;
        for s in &self.steps {
            let seed = self.seed(s, Some(a), Some(b), g);
            match s.bgp.probe_a_charged(p, w, &seed) {
                Ok((rows, rows_lease)) => {
                    for (_, _, ann) in rows {
                        if let Ann::Why(x) = ann {
                            for (wit, _) in x.supports {
                                if best.as_ref().is_none_or(|b| wit < *b) {
                                    best = Some(wit);
                                }
                            }
                        }
                    }
                    drop(rows_lease);
                }
                Err(e) => {
                    err = Some(e);
                    break;
                }
            }
        }
        p.prov = saved;
        if let Some(e) = err {
            return Err(e);
        }
        best.ok_or_else(|| Error::Corrupt("a path's recorded step does not hold".into()))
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
                if p.prov.is_none() {
                    let delta = s.bgp.delta(p)?;
                    let leases = p.take_output_leases_since(mark);
                    for (r, _) in delta {
                        let (a, b) = if self.forward {
                            (r[s.x], r[s.y])
                        } else {
                            (r[s.y], r[s.x])
                        };
                        let g = s.g.map_or(Id::UNDEF, |gp| r[gp]);
                        let f = [g, a, b];
                        if !seen.contains(&f) {
                            let next_cap =
                                sparkles_budget::sizes::table_grown(seen.capacity(), seen.len(), 1);
                            let need =
                                sparkles_budget::sizes::table_bytes(next_cap, fact_sz) as u64;
                            if need > seen_lease.bytes() {
                                seen_lease.try_set(need)?;
                            }
                            seen.insert(f);
                        }
                    }
                    drop(leases);
                } else {
                    let delta = s.bgp.delta_a(p)?;
                    let leases = p.take_output_leases_since(mark);
                    for (r, _, _) in delta {
                        let (a, b) = if self.forward {
                            (r[s.x], r[s.y])
                        } else {
                            (r[s.y], r[s.x])
                        };
                        let g = s.g.map_or(Id::UNDEF, |gp| r[gp]);
                        let f = [g, a, b];
                        if !seen.contains(&f) {
                            let next_cap =
                                sparkles_budget::sizes::table_grown(seen.capacity(), seen.len(), 1);
                            let need =
                                sparkles_budget::sizes::table_bytes(next_cap, fact_sz) as u64;
                            if need > seen_lease.bytes() {
                                seen_lease.try_set(need)?;
                            }
                            seen.insert(f);
                        }
                    }
                    drop(leases);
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
        let added = 32 * out.len() as u64;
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
        let id_sz = std::mem::size_of::<Id>();
        let preadmit_walk =
            |seen: &FxHashSet<Id>, stack: &Vec<Id>, lease: &mut ScratchLease| -> Result<()> {
                let next_seen_cap =
                    sparkles_budget::sizes::table_grown(seen.capacity(), seen.len(), 1);
                let next_stack_cap =
                    sparkles_budget::sizes::vec_grown(stack.capacity(), stack.len(), 1, id_sz);
                let need = (sparkles_budget::sizes::table_bytes(next_seen_cap, id_sz) as u64)
                    .saturating_add((next_stack_cap as u64) * id_sz as u64);
                if need > lease.bytes() {
                    lease.try_set(need)?;
                }
                Ok(())
            };
        preadmit_walk(&seen, &stack, &mut walk_lease)?;
        seen.insert(z);
        stack.push(z);
        while let Some(x) = stack.pop() {
            p.tick()?;
            for &y in self.next(p, w, false, g, x)?.iter() {
                if !seen.contains(&y) {
                    preadmit_walk(&seen, &stack, &mut walk_lease)?;
                    seen.insert(y);
                    stack.push(y);
                }
            }
        }
        let added = memo_bytes(seen.len());
        p.reserve_pass(added)?;
        let v: Arc<[Id]> = seen.into_iter().collect::<Vec<_>>().into();
        drop(stack);
        drop(walk_lease);
        self.cache.bytes += added;
        self.cache.reach.insert(key, v.clone());
        Ok(v)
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

/// A [`HashStore`] for path closures that routes fixed-point buffer reservations and
/// map capacity growth through the owning circuit's [`BudgetHandle`] during a pass.
#[derive(Debug)]
pub struct PathStore {
    inner: HashStore<Fact, Id>,
    budget: Option<BudgetHandle>,
    base: u64,
    pass_reserved: u64,
}

impl Clone for PathStore {
    fn clone(&self) -> Self {
        Self {
            inner: self.inner.clone(),
            budget: None,
            base: 0,
            pass_reserved: 0,
        }
    }
}

impl PathStore {
    fn new() -> Self {
        Self {
            // the key, the record and the map's slot overhead
            inner: HashStore::new(24 + 8 + 8),
            budget: None,
            base: 0,
            pass_reserved: 0,
        }
    }

    fn attach_budget(&mut self, budget: Option<BudgetHandle>) {
        self.budget = budget;
        self.base = self.inner.bytes();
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
        self.inner.contains(f)
    }

    #[inline]
    fn record(&self, f: &Fact) -> Option<Id> {
        self.inner.record(f)
    }

    #[inline]
    fn len(&self) -> usize {
        self.inner.len()
    }

    fn for_each(&self, visit: &mut dyn FnMut(&Fact, &Id)) {
        self.inner.for_each(visit);
    }

    fn bytes(&self) -> u64 {
        self.inner.bytes()
    }

    #[inline]
    fn insert(&mut self, f: Fact, r: Id) -> Result<bool> {
        if self.inner.contains(&f) {
            return Ok(false);
        }
        let cap = self.inner.capacity();
        let len = self.inner.len();
        if len >= cap {
            let next_cap = sparkles_budget::sizes::table_grown(cap, len, 1);
            let predicted = (next_cap as u64).saturating_mul(self.inner.fact_bytes());
            if predicted > self.base.saturating_add(self.pass_reserved) {
                self.sync_store_pass(predicted)?;
            }
        }
        let inserted = self.inner.insert(f, r)?;
        if inserted {
            let actual = self.inner.bytes();
            if let Err(e) = self.sync_store_pass(actual) {
                let _ = self.inner.remove(&f);
                return Err(e);
            }
        }
        Ok(inserted)
    }

    #[inline]
    fn set_record(&mut self, f: Fact, r: Id) -> Result<()> {
        self.inner.set_record(f, r)
    }

    #[inline]
    fn remove(&mut self, f: &Fact) -> Result<bool> {
        self.inner.remove(f)
    }

    fn clear(&mut self) -> Result<()> {
        self.inner.clear()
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
                    let (rows, rows_lease) = self.rows(p, Which::New, Some(s), None, Id::UNDEF)?;
                    for f in rows {
                        out.push((f, Id::UNDEF))?;
                    }
                    drop(rows_lease);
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
        for &(g, a, b, old, new) in self.edges(p)?.iter() {
            if !(old && new) {
                continue;
            }
            if self.support(p, Which::Old, g, a, b)? == self.support(p, Which::New, g, a, b)? {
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
        let w = self.support(p, Which::New, g, from, y)?;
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
        let max = p.max_memory_bytes;
        let (ch, ch_bytes) = self.fixed.build_charged(p, max)?;
        let ch_lease = ScratchLease::from_reserved(p.budget_handle(), ch_bytes);
        let mut out_lease = p.scratch_lease();
        let mut ann_bytes = 0u64;
        let mut out = self.rows_of(p, schema, &ends, ch, &mut ann_bytes, &mut out_lease)?;
        drop(ch_lease);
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
        let (ch, ch_bytes) = self.fixed.advance_charged(p, max)?;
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
        let mut quads_lease = p.scratch_lease();
        let mut quads: Vec<[Id; 4]> = Vec::new();
        let quad_sz = std::mem::size_of::<[Id; 4]>();
        let mut reserve_err: Option<Error> = None;
        self.node_quads(p, w, g, n, &mut |q| {
            let next_cap =
                sparkles_budget::sizes::vec_grown(quads.capacity(), quads.len(), 1, quad_sz);
            let need = (next_cap as u64).saturating_mul(quad_sz as u64);
            if need > quads_lease.bytes()
                && let Err(e) = quads_lease.try_set(need)
            {
                reserve_err = Some(e);
                return false;
            }
            quads.push(q);
            true
        })?;
        if let Some(e) = reserve_err {
            drop(quads);
            drop(quads_lease);
            return Err(e);
        }
        // in the union default graph, the named-graph quads that hold the triples
        let best = quads.into_iter().map(|q| (p.fact_key_of(&q), q)).min();
        drop(quads_lease);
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
