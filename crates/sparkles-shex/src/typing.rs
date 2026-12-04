//! The typing: (node, pair kind) pairs discovered breadth first from the fixed map, with
//! a three-valued local pre-check that keeps definitely failing pairs from expanding,
//! then refined per stratum to the greatest fixed point in parallel waves.
//!
//! **Discovery.** A pair is evaluated with every undecided reference read as unknown
//! (Kleene logic). A definite answer is final: `false` pairs are not expanded, which
//! prunes most of the graph when data are locally invalid. Otherwise the pairs it read
//! (the same node under another label, the values of its arcs under their constraints'
//! value expressions) become its edges and join the next frontier.
//!
//! **Refinement.** Strata are refined in increasing order; within one, every reference
//! is positive, so evaluation is monotone in the stratum's pairs. All undecided pairs
//! start alive (`true`); each wave re-evaluates the dirty ones against the current
//! typing, the failures become `false`, and the alive pairs with an edge to a failure
//! are the next wave's dirty set. What stays alive is the greatest fixed point. Lower
//! strata are final before a stratum starts, so `NOT` and EXTRA read final values.
//!
//! Nothing recurses through the data: one evaluation reads the typing and never
//! evaluates another pair, so a reference chain of any length costs no stack.

use crate::ir::{Ir, PairKind, Se, SeId, ShapeId, TcId, Tri};
use crate::matcher::{self, Budget};
use crate::nc::NcPlan;
use crate::neigh::{self, FetchOutcome, Neigh, SnapPlan};
use crate::semact::{ActCtx, Registry};
use parking_lot::RwLock;
use rayon::prelude::*;
use rustc_hash::{FxHashMap, FxHasher};
use sparkles_core::id::{Id, Tag};
use sparkles_core::sparql::output::{OutputBudget, OutputReservation};
use sparkles_core::store::Snapshot;
use sparkles_core::validation::DataGraph;
use sparkles_core::{Budget as Exceeded, BudgetKind};
use std::cell::RefCell;
use std::collections::VecDeque;
use std::hash::{Hash, Hasher};
use std::sync::Arc;
#[cfg(test)]
use std::sync::atomic::AtomicU64;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::time::Instant;

/// Pair states in the typing.
const UNDECIDED: u8 = 0;
const ALIVE: u8 = 1;
const TRUE: u8 = 2;
const FALSE: u8 = 3;

/// Evaluations between checks of the timeout and cancellation.
const CHECK_EVERY: usize = 256;
/// Pairs per parallel task, and the least pairs of a wave that run in parallel.
const CHUNK: usize = 256;
const PARALLEL_MIN: usize = 512;

/// Default byte cap of the per-validation raw neighbourhood cache.
const DEFAULT_NEIGH_CACHE_BYTES: u64 = 16 * 1024 * 1024;
/// Number of shards when the cache cap is large enough to shard cleanly.
const NEIGH_CACHE_SHARDS: usize = 16;
/// Conservative fixed per-entry container and `Arc` overhead in bytes.
const NEIGH_CACHE_ENTRY_OVERHEAD: u64 = 128;

/// A cached raw neighbourhood (store `Id`s only, never wave-dependent value verdicts).
enum CachedNeighData {
    FailFast,
    Ok(Neigh),
}

struct CachedNeigh {
    data: CachedNeighData,
    bytes: u64,
    // Keep the reservation last so `data` drops before memory credit is released.
    _reservation: OutputReservation,
}

#[derive(Default)]
struct NeighShard {
    map: FxHashMap<(Id, ShapeId), Arc<CachedNeigh>>,
    order: VecDeque<(Id, ShapeId)>,
    bytes: u64,
}

/// Bounded, memory-charged cache of raw `(node, shape)` neighbourhoods shared across
/// discovery and refinement waves for one immutable snapshot validation.
struct NeighCache {
    shards: Vec<RwLock<NeighShard>>,
    shard_cap: u64,
    #[cfg(test)]
    hits: AtomicU64,
    #[cfg(test)]
    misses: AtomicU64,
}

impl NeighCache {
    fn new(max_bytes: u64) -> Self {
        if max_bytes == 0 {
            return Self {
                shards: Vec::new(),
                shard_cap: 0,
                #[cfg(test)]
                hits: AtomicU64::new(0),
                #[cfg(test)]
                misses: AtomicU64::new(0),
            };
        }
        let num_shards = if max_bytes >= (NEIGH_CACHE_SHARDS as u64) * 4096 {
            NEIGH_CACHE_SHARDS
        } else {
            1
        };
        let shard_cap = max_bytes / num_shards as u64;
        let shards = (0..num_shards)
            .map(|_| RwLock::new(NeighShard::default()))
            .collect();
        Self {
            shards,
            shard_cap,
            #[cfg(test)]
            hits: AtomicU64::new(0),
            #[cfg(test)]
            misses: AtomicU64::new(0),
        }
    }

    #[inline]
    fn shard_index(&self, key: &(Id, ShapeId)) -> usize {
        if self.shards.len() == 1 {
            return 0;
        }
        let mut h = FxHasher::default();
        key.hash(&mut h);
        (h.finish() as usize) & (self.shards.len() - 1)
    }

    fn get(&self, key: (Id, ShapeId)) -> Option<Arc<CachedNeigh>> {
        if self.shards.is_empty() {
            return None;
        }
        let hit = self.shards[self.shard_index(&key)]
            .read()
            .map
            .get(&key)
            .cloned();
        #[cfg(test)]
        if hit.is_some() {
            self.hits.fetch_add(1, Ordering::Relaxed);
        } else {
            self.misses.fetch_add(1, Ordering::Relaxed);
        }
        hit
    }

    fn insert(
        &self,
        key: (Id, ShapeId),
        outcome: FetchOutcome,
        neigh: &Neigh,
        memory: &OutputBudget,
    ) -> sparkles_core::Result<()> {
        if self.shards.is_empty() {
            return Ok(());
        }
        let Some(bytes) = cached_neigh_bytes(outcome, neigh) else {
            return Ok(());
        };
        if bytes > self.shard_cap {
            return Ok(());
        }
        let mut shard = self.shards[self.shard_index(&key)].write();
        if shard.map.contains_key(&key) {
            return Ok(());
        }
        while shard.bytes.saturating_add(bytes) > self.shard_cap {
            let Some(old_key) = shard.order.pop_front() else {
                break;
            };
            if let Some(old) = shard.map.remove(&old_key) {
                shard.bytes = shard.bytes.saturating_sub(old.bytes);
                drop(old);
            }
        }
        let reservation = memory.reserve(bytes)?;
        let data = match outcome {
            FetchOutcome::FailFast => CachedNeighData::FailFast,
            FetchOutcome::Ok => CachedNeighData::Ok(clone_neigh_compact(neigh)),
        };
        let entry = Arc::new(CachedNeigh {
            data,
            bytes,
            _reservation: reservation,
        });
        shard.map.insert(key, entry);
        shard.order.push_back(key);
        shard.bytes = shard.bytes.saturating_add(bytes);
        Ok(())
    }

    #[cfg(test)]
    fn clear(&self) -> bool {
        let mut freed = false;
        for lock in &self.shards {
            let mut shard = lock.write();
            if !shard.map.is_empty() {
                freed = true;
                shard.map.clear();
                shard.map.shrink_to_fit();
                shard.order.clear();
                shard.order.shrink_to_fit();
                shard.bytes = 0;
            }
        }
        freed
    }

    #[cfg(test)]
    fn live_bytes(&self) -> u64 {
        self.shards.iter().map(|s| s.read().bytes).sum()
    }

    #[cfg(test)]
    fn entry_count(&self) -> usize {
        self.shards.iter().map(|s| s.read().map.len()).sum()
    }

    #[cfg(test)]
    fn stats(&self) -> (u64, u64) {
        (
            self.hits.load(Ordering::Relaxed),
            self.misses.load(Ordering::Relaxed),
        )
    }
}

fn clone_neigh_compact(n: &Neigh) -> Neigh {
    Neigh {
        node: n.node,
        preds: n.preds.as_slice().to_vec(),
        values: n.values.iter().map(|v| v.as_slice().to_vec()).collect(),
        closed_violation: n.closed_violation,
    }
}

fn cached_neigh_bytes(outcome: FetchOutcome, neigh: &Neigh) -> Option<u64> {
    let base =
        (std::mem::size_of::<CachedNeigh>() as u64).checked_add(NEIGH_CACHE_ENTRY_OVERHEAD)?;
    if outcome == FetchOutcome::FailFast {
        return Some(base);
    }
    let preds_bytes = u64::try_from(neigh.preds.len())
        .ok()?
        .checked_mul(std::mem::size_of::<Id>() as u64)?;
    let outer_bytes = u64::try_from(neigh.values.len())
        .ok()?
        .checked_mul(std::mem::size_of::<Vec<Id>>() as u64)?;
    let mut inner_bytes = 0u64;
    for v in &neigh.values {
        let b = u64::try_from(v.len())
            .ok()?
            .checked_mul(std::mem::size_of::<Id>() as u64)?;
        inner_bytes = inner_bytes.checked_add(b)?;
    }
    base.checked_add(preds_bytes)?
        .checked_add(outer_bytes)?
        .checked_add(inner_bytes)
}

fn neigh_cache_cap(opts: &crate::ValidateOptions) -> u64 {
    match opts
        .selector_query
        .as_ref()
        .and_then(|q| q.max_memory_bytes)
    {
        Some(limit) if limit < 4096 => 0,
        Some(limit) => DEFAULT_NEIGH_CACHE_BYTES.min(limit / 4),
        None => DEFAULT_NEIGH_CACHE_BYTES,
    }
}

/// The timeout and cancellation of a validation.
#[derive(Clone, Default)]
pub struct Limits {
    pub deadline: Option<Instant>,
    pub cancel: Option<Arc<AtomicBool>>,
    pub cancellation: Option<sparkles_core::task::Cancellation>,
}

impl Limits {
    /// [`sparkles_core::Error::Cancelled`] or [`sparkles_core::Error::Timeout`] once due.
    pub fn check(&self) -> sparkles_core::Result<()> {
        if self
            .cancel
            .as_ref()
            .is_some_and(|c| c.load(Ordering::Relaxed))
        {
            return Err(sparkles_core::Error::Cancelled);
        }
        if let Some(cancellation) = &self.cancellation {
            cancellation.check()?;
        }
        if self.deadline.is_some_and(|d| Instant::now() >= d) {
            return Err(sparkles_core::Error::Timeout);
        }
        Ok(())
    }
}

/// What evaluating pairs needs: the compiled schema resolved against a snapshot and a
/// data graph, and the limits.
pub struct Env<'a> {
    pub ir: &'a Ir,
    pub snap: &'a Arc<Snapshot>,
    pub data: &'a DataGraph,
    pub plan: SnapPlan,
    pub nc: NcPlan,
    /// the semantic-action handlers while typing (no `print` output kept)
    pub registry: Registry,
    /// map nodes that are not in the store, by the payload of their local id
    pub absent: Vec<sparkles_core::sparql::output::OwnedTerm>,
    pub output: &'a sparkles_core::sparql::output::SnapshotOutputRoot,
    pub max_partitions: Option<u64>,
    pub max_pairs: Option<usize>,
    pub limits: Limits,
    pub parallel: bool,
    pub pool: Option<Arc<rayon::ThreadPool>>,
    /// per shape expression: no reference or shape below it, so it is evaluated at the
    /// value instead of through a pair
    pure: Vec<bool>,
    /// the predicates whose incoming arcs a shape that extends others reads (empty when
    /// no shape does)
    pub(crate) ext_inverse: Vec<Id>,
    /// raw `(node, shape)` neighbourhood cache shared across discovery and refinement waves
    neigh_cache: NeighCache,
}

/// Per-thread scratch: a neighbourhood buffer and the semantic-action state.
pub struct Worker<'a> {
    pub neigh: Neigh,
    pub cx: ActCtx<'a>,
    evals: usize,
}

impl<'a> Worker<'a> {
    pub fn new(registry: &'a Registry, snap: &'a Snapshot) -> Worker<'a> {
        Worker {
            neigh: Neigh::default(),
            cx: ActCtx::new(registry, snap),
            evals: 0,
        }
    }
}

/// How evaluation reads the typing: the pair (node, kind).
pub type Read<'r> = dyn Fn(Id, PairKind) -> Tri + 'r;

/// Values known from outside a typing (an earlier typing of pairs a write cannot have
/// changed): a pair it answers is read as that value and never discovered.
pub type Fixed<'f> = dyn Fn(Id, PairKind) -> Option<bool> + Sync + 'f;

/// The final value of a pair, and whether it fails whatever the pairs it reads are:
/// `AlwaysFalse` when its evaluation with every reference unknown was already `false`
/// (a failing node constraint, say), so only a change to its own neighbourhood can make
/// it `true`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    True,
    False,
    AlwaysFalse,
}

impl Verdict {
    pub fn holds(self) -> bool {
        self == Verdict::True
    }
}

impl<'a> Env<'a> {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        ir: &'a Ir,
        snap: &'a Arc<Snapshot>,
        data: &'a DataGraph,
        prefixes: &crate::PrefixMap,
        absent: Vec<sparkles_core::sparql::output::OwnedTerm>,
        opts: &crate::ValidateOptions,
        output: &'a sparkles_core::sparql::output::SnapshotOutputRoot,
    ) -> Env<'a> {
        let mut pure = vec![None; ir.ses.len()];
        for se in 0..ir.ses.len() {
            is_pure(ir, SeId(se as u32), &mut pure);
        }
        Env {
            ir,
            snap,
            data,
            plan: SnapPlan::new(snap, ir),
            nc: NcPlan::new(snap, &ir.ncs).with_prefixes(prefixes),
            registry: Registry::new(false),
            absent,
            output,
            max_partitions: opts.max_partitions,
            max_pairs: opts.max_pairs,
            limits: Limits {
                deadline: opts
                    .deadline
                    .into_iter()
                    .chain(opts.timeout.map(|t| Instant::now() + t))
                    .min(),
                cancel: opts.cancel.clone(),
                cancellation: opts.cancellation.clone(),
            },
            parallel: opts.parallel,
            pool: opts.pool.clone(),
            pure: pure.into_iter().map(|p| p.unwrap_or(false)).collect(),
            ext_inverse: if ir.shapes.iter().any(|s| s.ext.is_some()) {
                Env::inverse_predicates(ir, snap)
            } else {
                Vec::new()
            },
            neigh_cache: NeighCache::new(neigh_cache_cap(opts)),
        }
    }

    #[cfg(test)]
    fn with_neigh_cache_bytes(mut self, max_bytes: u64) -> Self {
        self.neigh_cache = NeighCache::new(max_bytes);
        self
    }

    /// The term of a node id (map nodes not in the store included).
    pub fn term(&self, id: Id) -> sparkles_core::Result<sparkles_core::sparql::output::OwnedTerm> {
        if id.tag() == Tag::Local
            && let Some(t) = self.absent.get(id.payload() as usize)
        {
            return Ok(t.clone());
        }
        match self.output.term(id)? {
            Some(value) => Ok(value),
            None => self
                .output
                .budget()
                .copy_term(oxrdf::NamedNodeRef::new_unchecked("urn:x-sparkles:unknown").into()),
        }
    }

    /// Is `se` evaluated at the value, without a pair?
    pub fn is_pure(&self, se: SeId) -> bool {
        self.pure[se.index()]
    }

    /// Does `node` satisfy node constraint `nc`?
    pub fn nc_check(&self, nc: crate::ir::NcId, node: Id) -> anyhow::Result<bool> {
        if node.tag() == Tag::Local
            && let Some(t) = self.absent.get(node.payload() as usize)
        {
            return self.nc.check_term(nc, t.as_term());
        }
        self.nc.check(nc, node)
    }

    /// A pure shape expression at a node.
    pub fn eval_pure(&self, se: SeId, node: Id) -> anyhow::Result<bool> {
        Ok(match &self.ir.ses[se.index()] {
            Se::Nc(n) => self.nc_check(*n, node)?,
            Se::And(xs) => {
                for &x in xs {
                    if !self.eval_pure(x, node)? {
                        return Ok(false);
                    }
                }
                true
            }
            Se::Or(xs) => {
                for &x in xs {
                    if self.eval_pure(x, node)? {
                        return Ok(true);
                    }
                }
                false
            }
            Se::Not(x) => !self.eval_pure(*x, node)?,
            Se::Ref(_) | Se::Shape(_) | Se::External => {
                anyhow::bail!("internal: shape expression evaluated without the typing")
            }
        })
    }

    /// Does `node` satisfy `se` under the typing `read`?
    pub fn eval(
        &self,
        se: SeId,
        node: Id,
        read: &Read<'_>,
        w: &mut Worker<'_>,
    ) -> anyhow::Result<Tri> {
        Ok(match &self.ir.ses[se.index()] {
            Se::And(xs) => {
                let mut r = Tri::True;
                for &x in xs {
                    r = r.and(self.eval(x, node, read, w)?);
                    if r == Tri::False {
                        break;
                    }
                }
                r
            }
            Se::Or(xs) => {
                let mut r = Tri::False;
                for &x in xs {
                    r = r.or(self.eval(x, node, read, w)?);
                    if r == Tri::True {
                        break;
                    }
                }
                r
            }
            Se::Not(x) => !self.eval(*x, node, read, w)?,
            Se::Ref(k) => read(node, *k),
            Se::Nc(n) => Tri::from(self.nc_check(*n, node)?),
            Se::Shape(s) => self.shape(*s, node, read, w)?,
            Se::External => anyhow::bail!("an external shape has no definition"),
        })
    }

    /// Does `node` match shape `sid` under the typing `read`?
    fn shape(
        &self,
        sid: crate::ir::ShapeId,
        node: Id,
        read: &Read<'_>,
        w: &mut Worker<'_>,
    ) -> anyhow::Result<Tri> {
        if self.ir.shapes[sid.index()].ext.is_some() {
            return self.ext_shape(sid, node, read, w);
        }
        let shape = &self.ir.shapes[sid.index()];
        let key = (node, sid);
        let fetched = if let Some(entry) = self.neigh_cache.get(key) {
            match &entry.data {
                CachedNeighData::FailFast => return Ok(Tri::False),
                CachedNeighData::Ok(_) => Some(entry),
            }
        } else {
            let outcome = neigh::fetch(self.data, &self.plan, node, sid, &mut w.neigh)?;
            self.neigh_cache
                .insert(key, outcome, &w.neigh, self.output.budget())?;
            if outcome == FetchOutcome::FailFast {
                return Ok(Tri::False);
            }
            None
        };
        let neigh = match &fetched {
            Some(entry) => match &entry.data {
                CachedNeighData::Ok(n) => n,
                CachedNeighData::FailFast => unreachable!(),
            },
            None => &w.neigh,
        };
        self.match_shape(shape, neigh, read, &mut w.cx)
    }

    fn match_shape(
        &self,
        shape: &crate::ir::ShapeIr,
        neigh: &Neigh,
        read: &Read<'_>,
        cx: &mut ActCtx<'_>,
    ) -> anyhow::Result<Tri> {
        let error = RefCell::new(None);
        let value = |v: Id, tc: TcId| self.value(shape, tc, v, read, &error);
        let mut budget = Budget::new(self.max_partitions);
        let r =
            matcher::matches_budgeted(shape, neigh, &value, &mut budget, cx, self.output.budget())?;
        match error.into_inner() {
            Some(e) => Err(e),
            None => Ok(r),
        }
    }

    /// Does value `v` satisfy the value expression of constraint `tc`: at the value for a
    /// pure expression, through the pair otherwise.
    pub fn value(
        &self,
        shape: &crate::ir::ShapeIr,
        tc: TcId,
        v: Id,
        read: &Read<'_>,
        error: &RefCell<Option<anyhow::Error>>,
    ) -> Tri {
        let t = &shape.tcs[tc.index()];
        let Some(se) = t.value else {
            return Tri::True;
        };
        if self.is_pure(se) {
            return match self.eval_pure(se, v) {
                Ok(b) => Tri::from(b),
                Err(e) => {
                    error.borrow_mut().get_or_insert(e);
                    Tri::False
                }
            };
        }
        match t.pair {
            Some(k) => read(v, k),
            None => {
                let e = anyhow::anyhow!("internal: a value expression without a pair kind");
                error.borrow_mut().get_or_insert(e);
                Tri::False
            }
        }
    }

    /// Run `f` on each item with per-task scratch: in parallel chunks for large inputs,
    /// checking the limits every [`CHECK_EVERY`] evaluations.
    pub fn par_map<T, F>(&self, registry: &Registry, items: &[u32], f: F) -> anyhow::Result<Vec<T>>
    where
        T: Send,
        F: Fn(&mut Worker<'_>, u32) -> anyhow::Result<T> + Sync,
    {
        let chunk = |xs: &[u32]| -> anyhow::Result<Vec<T>> {
            let mut w = Worker::new(registry, self.snap);
            let mut out = Vec::with_capacity(xs.len());
            for &x in xs {
                if w.evals.is_multiple_of(CHECK_EVERY) {
                    self.limits.check()?;
                }
                w.evals += 1;
                out.push(f(&mut w, x)?);
            }
            Ok(out)
        };
        if !self.parallel || items.len() < PARALLEL_MIN {
            return chunk(items);
        }
        let run =
            || -> Vec<anyhow::Result<Vec<T>>> { items.par_chunks(CHUNK).map(chunk).collect() };
        let parts = match &self.pool {
            Some(pool) => pool.install(run),
            None => run(),
        };
        let mut out = Vec::with_capacity(items.len());
        for p in parts {
            out.extend(p?);
        }
        Ok(out)
    }
}

/// Is `se` free of references and shapes (memoized in `memo`)?
fn is_pure(ir: &Ir, se: SeId, memo: &mut [Option<bool>]) -> bool {
    if let Some(p) = memo[se.index()] {
        return p;
    }
    // a provisional answer stops cycles, which only go through references
    memo[se.index()] = Some(false);
    let p = match &ir.ses[se.index()] {
        Se::Nc(_) => true,
        Se::And(xs) | Se::Or(xs) => xs.iter().all(|&x| is_pure(ir, x, memo)),
        Se::Not(x) => is_pure(ir, *x, memo),
        Se::Ref(_) | Se::Shape(_) | Se::External => false,
    };
    memo[se.index()] = Some(p);
    p
}

/// The typing graph: the discovered pairs, their edges and their states.
pub struct Typing {
    index: FxHashMap<(Id, PairKind), u32>,
    pairs: Vec<(Id, PairKind)>,
    state: Vec<AtomicU8>,
    /// the pairs each pair read (forward edges), as offsets into `edges`
    starts: Vec<u32>,
    edges: Vec<u32>,
    /// the pairs that failed with every reference unknown (see [`Verdict::AlwaysFalse`])
    always_false: Vec<bool>,
    /// refinement waves per stratum
    pub waves: Vec<usize>,
    /// pair evaluations
    pub evaluations: u64,
}

impl Typing {
    /// The number of discovered pairs.
    pub fn len(&self) -> usize {
        self.pairs.len()
    }

    pub fn is_empty(&self) -> bool {
        self.pairs.is_empty()
    }

    /// The index of a pair, if discovered.
    pub fn get(&self, node: Id, kind: PairKind) -> Option<u32> {
        self.index.get(&(node, kind)).copied()
    }

    /// The final value of a discovered pair.
    pub fn value(&self, idx: u32) -> bool {
        self.state[idx as usize].load(Ordering::Relaxed) == TRUE
    }

    /// The typing as evaluation reads it: decided and alive pairs, `Unknown` for the
    /// rest.
    pub fn read(&self, node: Id, kind: PairKind) -> Tri {
        self.read_with(node, kind, None)
    }

    /// [`Typing::read`], with the pairs it has not discovered read from `fixed`.
    pub fn read_with(&self, node: Id, kind: PairKind, fixed: Option<&Fixed<'_>>) -> Tri {
        match self.get(node, kind) {
            Some(i) => match self.state[i as usize].load(Ordering::Relaxed) {
                ALIVE | TRUE => Tri::True,
                FALSE => Tri::False,
                _ => Tri::Unknown,
            },
            None => match fixed.and_then(|f| f(node, kind)) {
                Some(b) => Tri::from(b),
                None => Tri::Unknown,
            },
        }
    }

    /// Every discovered pair and its verdict.
    pub fn values(&self) -> impl Iterator<Item = ((Id, PairKind), Verdict)> + '_ {
        self.pairs.iter().enumerate().map(|(i, &p)| {
            let v = if self.value(i as u32) {
                Verdict::True
            } else if self.always_false[i] {
                Verdict::AlwaysFalse
            } else {
                Verdict::False
            };
            (p, v)
        })
    }

    /// The value of a pair decided for good, if it is.
    fn decided(&self, node: Id, kind: PairKind) -> Option<bool> {
        match self.state[self.get(node, kind)? as usize].load(Ordering::Relaxed) {
            TRUE => Some(true),
            FALSE => Some(false),
            _ => None,
        }
    }

    fn intern(&mut self, pair: (Id, PairKind), max_pairs: Option<usize>) -> anyhow::Result<u32> {
        if let Some(&i) = self.index.get(&pair) {
            return Ok(i);
        }
        let i = self.pairs.len() as u32;
        if let Some(limit) = max_pairs
            && self.pairs.len() >= limit
        {
            return Err(sparkles_core::Error::BudgetExceeded(Exceeded {
                kind: BudgetKind::ValidationWork,
                limit: limit as u64,
                requested: limit as u64 + 1,
            })
            .into());
        }
        self.index.insert(pair, i);
        self.pairs.push(pair);
        self.state.push(AtomicU8::new(UNDECIDED));
        Ok(i)
    }
}

/// Compute the typing of the pairs reachable from `seeds`.
pub fn run(env: &Env<'_>, seeds: &[(Id, PairKind)]) -> anyhow::Result<Typing> {
    run_fixed(env, seeds, None)
}

/// [`run`], with the pairs `fixed` answers read as its values: they are not discovered,
/// so the typing reaches only the pairs it does not know.
pub fn run_fixed(
    env: &Env<'_>,
    seeds: &[(Id, PairKind)],
    fixed: Option<&Fixed<'_>>,
) -> anyhow::Result<Typing> {
    let mut t = Typing {
        index: FxHashMap::default(),
        pairs: Vec::new(),
        state: Vec::new(),
        starts: vec![0],
        edges: Vec::new(),
        always_false: Vec::new(),
        waves: Vec::new(),
        evaluations: 0,
    };
    for &s in seeds {
        t.intern(s, env.max_pairs)?;
    }
    discover(env, &mut t, fixed)?;
    refine(env, &mut t, fixed)?;
    Ok(t)
}

/// Breadth-first discovery with the three-valued pre-check.
fn discover(env: &Env<'_>, t: &mut Typing, fixed: Option<&Fixed<'_>>) -> anyhow::Result<()> {
    let mut lo = 0usize;
    while lo < t.pairs.len() {
        env.limits.check()?;
        let hi = t.pairs.len();
        let frontier: Vec<u32> = (lo as u32..hi as u32).collect();
        t.evaluations += frontier.len() as u64;
        let tr: &Typing = t;
        let results = env.par_map(&env.registry, &frontier, |w, i| {
            let (node, kind) = tr.pairs[i as usize];
            let reads = RefCell::new(Vec::new());
            // whether a read answered with a value (the result may depend on it)
            let definite = std::cell::Cell::new(false);
            // decided pairs are final; the others are unknown and become edges
            let read = |n: Id, k: PairKind| match tr.decided(n, k) {
                Some(b) => {
                    definite.set(true);
                    Tri::from(b)
                }
                None => match fixed
                    .filter(|_| tr.get(n, k).is_none())
                    .and_then(|f| f(n, k))
                {
                    Some(b) => {
                        definite.set(true);
                        Tri::from(b)
                    }
                    None => {
                        reads.borrow_mut().push((n, k));
                        Tri::Unknown
                    }
                },
            };
            let r = env.eval(env.ir.pairs[kind.index()].se, node, &read, w)?;
            let mut reads = reads.into_inner();
            if r != Tri::Unknown {
                reads.clear();
            }
            let always_false = r == Tri::False && !definite.get();
            Ok((r, reads, always_false))
        })?;
        for (i, (r, mut reads, always_false)) in results.into_iter().enumerate() {
            t.always_false.push(always_false);
            let state = match r {
                Tri::True => TRUE,
                Tri::False => FALSE,
                Tri::Unknown => ALIVE,
            };
            t.state[lo + i].store(state, Ordering::Relaxed);
            reads.sort_unstable();
            reads.dedup();
            for p in reads {
                let j = t.intern(p, env.max_pairs)?;
                t.edges.push(j);
            }
            t.starts.push(t.edges.len() as u32);
        }
        lo = hi;
    }
    Ok(())
}

/// Per stratum, the greatest fixed point in waves.
fn refine(env: &Env<'_>, t: &mut Typing, fixed: Option<&Fixed<'_>>) -> anyhow::Result<()> {
    let n = t.pairs.len();
    // reverse edges
    let mut rstarts = vec![0u32; n + 1];
    for &j in &t.edges {
        rstarts[j as usize + 1] += 1;
    }
    for i in 0..n {
        rstarts[i + 1] += rstarts[i];
    }
    let mut fill = rstarts.clone();
    let mut redges = vec![0u32; t.edges.len()];
    for i in 0..n {
        for &j in &t.edges[t.starts[i] as usize..t.starts[i + 1] as usize] {
            redges[fill[j as usize] as usize] = i as u32;
            fill[j as usize] += 1;
        }
    }
    let stratum = |i: usize| env.ir.pairs[t.pairs[i].1.index()].stratum;
    let last = env.ir.strata.max(1) - 1;
    let mut by_stratum: Vec<Vec<u32>> = vec![Vec::new(); last as usize + 1];
    for i in 0..n {
        if t.state[i].load(Ordering::Relaxed) == ALIVE {
            by_stratum[stratum(i).min(last) as usize].push(i as u32);
        }
    }
    let mut mark = vec![usize::MAX; n];
    let mut waves = 0usize;
    let mut per_stratum = Vec::with_capacity(by_stratum.len());
    for (s, alive) in by_stratum.iter().enumerate() {
        let s = s as u32;
        let first = waves;
        let mut dirty = alive.clone();
        while !dirty.is_empty() {
            env.limits.check()?;
            waves += 1;
            t.evaluations += dirty.len() as u64;
            let tr: &Typing = t;
            let failed = env.par_map(&env.registry, &dirty, |w, i| {
                let (node, kind) = tr.pairs[i as usize];
                let read = |n: Id, k: PairKind| tr.read_with(n, k, fixed);
                match env.eval(env.ir.pairs[kind.index()].se, node, &read, w)? {
                    Tri::Unknown => anyhow::bail!("internal: a pair read an undiscovered pair"),
                    r => Ok(r == Tri::False),
                }
            })?;
            let failed: Vec<u32> = dirty
                .iter()
                .zip(failed)
                .filter_map(|(&i, f)| f.then_some(i))
                .collect();
            for &f in &failed {
                t.state[f as usize].store(FALSE, Ordering::Relaxed);
            }
            dirty.clear();
            for &f in &failed {
                let f = f as usize;
                for &q in &redges[rstarts[f] as usize..rstarts[f + 1] as usize] {
                    let qi = q as usize;
                    // readers in higher strata wait for their own stratum
                    if mark[qi] != waves
                        && t.state[qi].load(Ordering::Relaxed) == ALIVE
                        && stratum(qi).min(last) == s
                    {
                        mark[qi] = waves;
                        dirty.push(q);
                    }
                }
            }
            dirty.sort_unstable();
        }
        per_stratum.push(waves - first);
        for &i in alive {
            let _ = t.state[i as usize].compare_exchange(
                ALIVE,
                TRUE,
                Ordering::Relaxed,
                Ordering::Relaxed,
            );
        }
    }
    t.waves = per_stratum;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        Association, NoImports, NodeSelector, Schema, ShapeLabel, ShapeMap, ValidateOptions,
    };
    use oxrdf::NamedNode;
    use sparkles_core::io::{RdfFormat, Source};
    use sparkles_core::sparql::QueryOptions;
    use sparkles_core::store::{Store, StoreOptions};

    const EX: &str = "http://ex.org/";

    fn make_store(ttl: &str) -> Arc<Snapshot> {
        let s = Store::in_memory(StoreOptions::default());
        let doc = format!("@prefix ex: <{EX}> .\n{ttl}");
        s.load(&[Source::from_bytes(
            doc.into_bytes(),
            RdfFormat::Turtle,
            None,
        )])
        .unwrap();
        s.snapshot()
    }

    fn make_schema(body: &str) -> crate::CompiledSchema {
        let text =
            format!("PREFIX ex: <{EX}> PREFIX xsd: <http://www.w3.org/2001/XMLSchema#>\n{body}");
        let parsed = Schema::parse_shexc(&text, None).unwrap();
        crate::compile(&parsed, &NoImports).unwrap()
    }

    fn iri_id(snap: &Snapshot, local: &str) -> Id {
        snap.lookup_iri(&format!("{EX}{local}")).unwrap()
    }

    #[test]
    fn raw_neigh_cache_reuses_across_waves_without_stale_classifications() {
        // Recursive overlapping-predicate flat `EachOf` chain:
        // n0 -> n1 -> n2 -> n3 -> n4 -> n5 (n5 is missing `ex:ok`, so failure propagates
        // backward wave-by-wave). Every node is evaluated in discovery and then again
        // in multiple refinement waves with changing typing reads.
        let ttl = "
            ex:good a ex:Good .
            ex:n0 ex:ok 1 ; ex:next ex:n1 , ex:good .
            ex:n1 ex:ok 1 ; ex:next ex:n2 , ex:good .
            ex:n2 ex:ok 1 ; ex:next ex:n3 , ex:good .
            ex:n3 ex:ok 1 ; ex:next ex:n4 , ex:good .
            ex:n4 ex:ok 1 ; ex:next ex:n5 , ex:good .
            ex:n5 ex:next ex:good , ex:good .
            ex:c0 ex:ok 1 ; ex:next ex:c1 , ex:good .
            ex:c1 ex:ok 1 ; ex:next ex:c0 , ex:good .
        ";
        let snap = make_store(ttl);
        let schema = make_schema(
            "ex:Good { a [ex:Good] }
             ex:Chain { ex:ok [1] ; ex:next @ex:Chain ; ex:next @ex:Good }",
        );
        let data = DataGraph::new(snap.clone(), None, &[], &[]).unwrap();
        let opts = ValidateOptions {
            parallel: false,
            ..Default::default()
        };
        let output = crate::shapemap::output_root(&snap, &opts, None).unwrap();
        let kind = schema.label(&format!("{EX}Chain")).unwrap();
        let seeds = vec![(iri_id(&snap, "n0"), kind), (iri_id(&snap, "c0"), kind)];

        let env_cached = Env::new(
            schema.ir(),
            &snap,
            &data,
            schema.prefixes(),
            Vec::new(),
            &opts,
            &output,
        );
        let env_uncached = Env::new(
            schema.ir(),
            &snap,
            &data,
            schema.prefixes(),
            Vec::new(),
            &opts,
            &output,
        )
        .with_neigh_cache_bytes(0);

        let t_cached = run(&env_cached, &seeds).unwrap();
        let t_uncached = run(&env_uncached, &seeds).unwrap();

        let map_cached: FxHashMap<_, _> = t_cached.values().collect();
        let map_uncached: FxHashMap<_, _> = t_uncached.values().collect();
        assert_eq!(map_cached, map_uncached);

        // Broken chain must be FALSE all the way back to n0 (proving wave-2+ reads
        // were NOT served from stale wave-1 classifications!), while valid cycle c0/c1
        // must be TRUE.
        for i in 0..=5 {
            assert!(!map_cached[&(iri_id(&snap, &format!("n{i}")), kind)].holds());
        }
        assert!(map_cached[&(iri_id(&snap, "c0"), kind)].holds());
        assert!(map_cached[&(iri_id(&snap, "c1"), kind)].holds());

        // Cache must actually serve hits across refinement waves.
        let (hits, misses) = env_cached.neigh_cache.stats();
        assert!(misses > 0);
        assert!(hits > 0, "expected cache hits across refinement waves");
        assert!(env_cached.neigh_cache.live_bytes() > 0);
        assert!(env_cached.neigh_cache.live_bytes() <= DEFAULT_NEIGH_CACHE_BYTES);
    }

    #[test]
    fn raw_neigh_cache_bounds_memory_and_charges_output_budget() {
        let mut ttl = String::new();
        for i in 0..60 {
            let next = (i + 1) % 60;
            ttl.push_str(&format!("ex:n{i} ex:tag \"t\" ; ex:link ex:n{next} .\n"));
        }
        let snap = make_store(&ttl);
        let schema = make_schema("ex:N { ex:tag . ; ex:link @ex:N }");
        let data = DataGraph::new(snap.clone(), None, &[], &[]).unwrap();
        let kind = schema.label(&format!("{EX}N")).unwrap();
        let seeds: Vec<_> = (0..60)
            .map(|i| (iri_id(&snap, &format!("n{i}")), kind))
            .collect();

        // 1. Strict cache cap: live bytes stay <= cap and eviction occurs while results match.
        let cap = 1024u64;
        let opts = ValidateOptions {
            parallel: false,
            ..Default::default()
        };
        let output = crate::shapemap::output_root(&snap, &opts, None).unwrap();
        let env_small = Env::new(
            schema.ir(),
            &snap,
            &data,
            schema.prefixes(),
            Vec::new(),
            &opts,
            &output,
        )
        .with_neigh_cache_bytes(cap);
        let env_none = Env::new(
            schema.ir(),
            &snap,
            &data,
            schema.prefixes(),
            Vec::new(),
            &opts,
            &output,
        )
        .with_neigh_cache_bytes(0);

        let t_small = run(&env_small, &seeds).unwrap();
        let t_none = run(&env_none, &seeds).unwrap();
        let m_small: FxHashMap<_, _> = t_small.values().collect();
        let m_none: FxHashMap<_, _> = t_none.values().collect();
        assert_eq!(m_small, m_none);
        assert!(env_small.neigh_cache.live_bytes() <= cap);
        assert!(
            env_small.neigh_cache.entry_count() < 60,
            "expected eviction under strict byte cap"
        );

        // 2. OutputBudget charging: cached entries genuinely hold OutputBudget credit and
        //    release it on clear/drop.
        let limit = 64 * 1024;
        let budgeted_opts = ValidateOptions {
            parallel: false,
            selector_query: Some(QueryOptions {
                max_memory_bytes: Some(limit),
                ..Default::default()
            }),
            ..Default::default()
        };
        let budgeted_root = crate::shapemap::output_root(&snap, &budgeted_opts, None).unwrap();
        let env_charged = Env::new(
            schema.ir(),
            &snap,
            &data,
            schema.prefixes(),
            Vec::new(),
            &budgeted_opts,
            &budgeted_root,
        );
        let t_charged = run(&env_charged, &seeds).unwrap();
        assert_eq!(t_charged.len(), 60);
        let live = env_charged.neigh_cache.live_bytes();
        assert!(live > 0);
        assert!(live <= limit / 4);
        let probe_bytes = limit - live + 1;
        // Part A: clearing the cache releases its OutputBudget credit so a reservation
        // of `limit - live + 1` succeeds.
        assert!(env_charged.neigh_cache.clear());
        assert_eq!(env_charged.neigh_cache.live_bytes(), 0);
        let after_clear = budgeted_root.budget().reserve(probe_bytes);
        assert!(
            after_clear.is_ok(),
            "expected cache clear to release OutputBudget credit: {:?}",
            after_clear.as_ref().err()
        );
        drop(after_clear);
        // Part B: repopulating the cache charges OutputBudget so the exact same
        // reservation of `limit - live + 1` now fails with BudgetExceeded(Memory).
        let t_repop = run(&env_charged, &seeds).unwrap();
        assert_eq!(t_repop.len(), 60);
        assert_eq!(env_charged.neigh_cache.live_bytes(), live);
        let blocked = budgeted_root.budget().reserve(probe_bytes);
        assert!(
            matches!(
                blocked,
                Err(sparkles_core::Error::BudgetExceeded(b)) if b.kind == BudgetKind::Memory
            ),
            "expected cache reservations to charge OutputBudget"
        );
    }

    #[test]
    fn recursive_schema_parity_with_extra_closed_one_of_and_semacts() {
        let ttl = "
            ex:h1 a ex:H1 ; ex:v 1 .
            ex:h2 a ex:H2 ; ex:v 2 .
            ex:a a ex:A ; ex:p ex:h1 , ex:h2 , ex:noise ; ex:q ex:b .
            ex:b a ex:A ; ex:p ex:h1 , ex:h2 ; ex:q ex:a .
            ex:c a ex:H1 ; ex:v 1 ; ex:extraPred 1 .
            ex:d ex:r 1 , 2 .
        ";
        let snap = make_store(ttl);
        let schema = make_schema(
            "ex:Main EXTRA ex:p {
                a [ex:A] ;
                ex:p @ex:Helper1 ;
                ex:p @ex:Helper2 ? ;
                ex:q @ex:Main ?
             }
             ex:Helper1 CLOSED { a [ex:H1] ; ex:v [1] }
             ex:Helper2 CLOSED { a [ex:H2] ; ex:v [2] }
             ex:Choice { (ex:r [1 2] | ex:r [2 3]){2} %<http://shex.io/extensions/Test/>{ print(o) %} }",
        );
        let map = ShapeMap(vec![
            Association {
                node: NodeSelector::Term(NamedNode::new_unchecked(format!("{EX}a")).into()),
                shape: ShapeLabel::Iri(format!("{EX}Main")),
            },
            Association {
                node: NodeSelector::Term(NamedNode::new_unchecked(format!("{EX}b")).into()),
                shape: ShapeLabel::Iri(format!("{EX}Main")),
            },
            Association {
                node: NodeSelector::Term(NamedNode::new_unchecked(format!("{EX}c")).into()),
                shape: ShapeLabel::Iri(format!("{EX}Helper1")),
            },
            Association {
                node: NodeSelector::Term(NamedNode::new_unchecked(format!("{EX}d")).into()),
                shape: ShapeLabel::Iri(format!("{EX}Choice")),
            },
        ]);

        let seq = crate::validate(
            &snap,
            &schema,
            &map,
            &ValidateOptions {
                parallel: false,
                semact_trace: true,
                ..Default::default()
            },
        )
        .unwrap();
        let par = crate::validate(
            &snap,
            &schema,
            &map,
            &ValidateOptions {
                parallel: true,
                semact_trace: true,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(seq.results, par.results);
        assert_eq!(seq.results[0].status, crate::Status::Conformant);
        assert_eq!(seq.results[1].status, crate::Status::Conformant);
        assert_eq!(seq.results[2].status, crate::Status::Nonconformant);
        assert_eq!(seq.results[3].status, crate::Status::Conformant);
        assert_eq!(seq.results[3].prints.len(), 1);

        // Verify cached typing matches uncached typing identically.
        let data = DataGraph::new(snap.clone(), None, &[], &[]).unwrap();
        let opts = ValidateOptions {
            parallel: false,
            ..Default::default()
        };
        let output = crate::shapemap::output_root(&snap, &opts, None).unwrap();
        let seeds = vec![
            (
                iri_id(&snap, "a"),
                schema.label(&format!("{EX}Main")).unwrap(),
            ),
            (
                iri_id(&snap, "b"),
                schema.label(&format!("{EX}Main")).unwrap(),
            ),
            (
                iri_id(&snap, "c"),
                schema.label(&format!("{EX}Helper1")).unwrap(),
            ),
            (
                iri_id(&snap, "d"),
                schema.label(&format!("{EX}Choice")).unwrap(),
            ),
        ];
        let env_cached = Env::new(
            schema.ir(),
            &snap,
            &data,
            schema.prefixes(),
            Vec::new(),
            &opts,
            &output,
        );
        let env_uncached = Env::new(
            schema.ir(),
            &snap,
            &data,
            schema.prefixes(),
            Vec::new(),
            &opts,
            &output,
        )
        .with_neigh_cache_bytes(0);
        let tc: FxHashMap<_, _> = run(&env_cached, &seeds).unwrap().values().collect();
        let tu: FxHashMap<_, _> = run(&env_uncached, &seeds).unwrap().values().collect();
        assert_eq!(tc, tu);
    }
}
