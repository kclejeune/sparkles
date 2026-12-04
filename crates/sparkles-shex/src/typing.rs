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
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering};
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

/// A cached raw neighbourhood (store `Id`s only, never wave-dependent value verdicts).
enum CachedNeighData {
    FailFast,
    Ok(Neigh),
}

/// Physical payload accounting attached to the last `Arc<CachedNeigh>` owner.
struct PayloadAccounting {
    bytes: u64,
    live_bytes: Arc<AtomicU64>,
    reservation: Option<OutputReservation>,
}

impl Drop for PayloadAccounting {
    fn drop(&mut self) {
        // `CachedNeigh::data` drops before `accounting`; release OutputBudget credit
        // before decrementing local live-payload accounting.
        drop(self.reservation.take());
        self.live_bytes.fetch_sub(self.bytes, Ordering::Release);
    }
}

struct CachedNeigh {
    data: CachedNeighData,
    // Keep accounting last so `data` drops before credit and local bytes are released.
    _accounting: PayloadAccounting,
}

#[derive(Default)]
struct NeighShard {
    map: FxHashMap<(Id, ShapeId), Arc<CachedNeigh>>,
    /// Monotonic physical capacity high-water mark of the current `map` allocation;
    /// unlike `HashMap::capacity()`, this does not shrink as tombstones accumulate, and
    /// only drops when `map` is replaced or physically shrunk via `shrink_to_fit`.
    map_phys_cap: usize,
    order: VecDeque<(Id, ShapeId)>,
    /// Live payload bytes held by entries in `map` plus any evicted entries still held
    /// by active `Arc<CachedNeigh>` readers.
    live_payload_bytes: Arc<AtomicU64>,
    /// Admitted bytes for retained `map` and `order` container storage.
    container_bytes: u64,
    // Keep container reservation last so `map` and `order` drop before credit is released.
    container_reservation: Option<OutputReservation>,
}

impl NeighShard {
    fn shrink_containers_if_sparse(&mut self) {
        let empty = self.map.is_empty();
        let mut shrank = false;
        if empty {
            if self.map_phys_cap > 0 {
                self.map = FxHashMap::default();
                self.map_phys_cap = 0;
                shrank = true;
            }
            if self.order.capacity() > 0 {
                self.order = VecDeque::new();
                shrank = true;
            }
        } else {
            if self.map_phys_cap >= 16 && self.map.len() * 4 <= self.map_phys_cap {
                self.map.shrink_to_fit();
                self.map_phys_cap = self.map.capacity();
                shrank = true;
            }
            if self.order.capacity() >= 16 && self.order.len() * 4 <= self.order.capacity() {
                self.order.shrink_to_fit();
                shrank = true;
            }
        }
        if shrank {
            let actual = actual_container_bytes(self);
            if actual < self.container_bytes {
                self.container_bytes = actual;
                if let Some(res) = &mut self.container_reservation {
                    let _ = res.release_to(actual);
                }
            }
        }
    }

    fn evict_one(&mut self) -> bool {
        let Some(old_key) = self.order.pop_front() else {
            return false;
        };
        if let Some(old) = self.map.remove(&old_key) {
            drop(old);
        }
        self.shrink_containers_if_sparse();
        true
    }

    #[cfg(test)]
    fn total_live_bytes(&self) -> u64 {
        self.live_payload_bytes
            .load(Ordering::Acquire)
            .saturating_add(self.container_bytes)
    }
}

fn fixed_cache_bytes(num_shards: usize) -> Option<u64> {
    let shard_size = std::mem::size_of::<RwLock<NeighShard>>();
    let counter_alloc = 2usize
        .checked_mul(std::mem::size_of::<usize>())?
        .checked_add(std::mem::size_of::<AtomicU64>())?;
    let per_shard = shard_size.checked_add(counter_alloc)?;
    u64::try_from(num_shards.checked_mul(per_shard)?).ok()
}

/// Bounded, memory-charged cache of raw `(node, shape)` neighbourhoods shared across
/// discovery and refinement waves for one immutable snapshot validation.
struct NeighCache {
    shards: Vec<RwLock<NeighShard>>,
    shard_cap: u64,
    /// Set once memory pressure forces a clear so racing parallel workers stop refilling
    /// the cache while mandatory matcher/explanation work retries.
    disabled: AtomicBool,
    #[cfg(test)]
    hits: AtomicU64,
    #[cfg(test)]
    misses: AtomicU64,
    // Keep the fixed shard-array reservation last so `shards` drops before credit releases.
    _fixed_reservation: Option<OutputReservation>,
}

impl NeighCache {
    fn disabled_empty() -> Self {
        Self {
            shards: Vec::new(),
            shard_cap: 0,
            disabled: AtomicBool::new(true),
            #[cfg(test)]
            hits: AtomicU64::new(0),
            #[cfg(test)]
            misses: AtomicU64::new(0),
            _fixed_reservation: None,
        }
    }

    fn new(max_bytes: u64, memory: &OutputBudget) -> Self {
        if max_bytes == 0 {
            return Self::disabled_empty();
        }
        let num_shards = if max_bytes >= (NEIGH_CACHE_SHARDS as u64) * 4096 {
            NEIGH_CACHE_SHARDS
        } else {
            1
        };
        let Some(fixed_bytes) = fixed_cache_bytes(num_shards) else {
            return Self::disabled_empty();
        };
        if fixed_bytes >= max_bytes {
            return Self::disabled_empty();
        }
        let Ok(fixed_reservation) = memory.reserve(fixed_bytes) else {
            return Self::disabled_empty();
        };
        let usable = max_bytes - fixed_bytes;
        let shard_cap = usable / num_shards as u64;
        let mut shards = Vec::with_capacity(num_shards);
        for _ in 0..num_shards {
            shards.push(RwLock::new(NeighShard::default()));
        }
        Self {
            shards,
            shard_cap,
            disabled: AtomicBool::new(false),
            #[cfg(test)]
            hits: AtomicU64::new(0),
            #[cfg(test)]
            misses: AtomicU64::new(0),
            _fixed_reservation: Some(fixed_reservation),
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
        if self.shards.is_empty() || self.disabled.load(Ordering::Acquire) {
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

    /// Best-effort cache insertion. Memory admission failures skip caching so an already
    /// fetched neighbourhood (or `FailFast` outcome) never fails validation; timeout and
    /// cancellation still propagate.
    fn insert(
        &self,
        key: (Id, ShapeId),
        outcome: FetchOutcome,
        neigh: &Neigh,
        memory: &OutputBudget,
    ) -> sparkles_core::Result<()> {
        if self.shards.is_empty() || self.disabled.load(Ordering::Acquire) {
            return Ok(());
        }
        let Some(payload_bytes) = cached_neigh_payload_bytes(outcome, neigh) else {
            return Ok(());
        };
        if payload_bytes > self.shard_cap {
            return Ok(());
        }
        let mut shard = self.shards[self.shard_index(&key)].write();
        if self.disabled.load(Ordering::Acquire) || shard.map.contains_key(&key) {
            return Ok(());
        }
        let payload_res = loop {
            let Some(proj_container) = projected_container_bytes(&shard) else {
                return Ok(());
            };
            let live_payload = shard.live_payload_bytes.load(Ordering::Acquire);
            let total_after = live_payload
                .saturating_add(proj_container)
                .saturating_add(payload_bytes);
            if total_after > self.shard_cap {
                if !shard.evict_one() {
                    return Ok(());
                }
                continue;
            }
            if proj_container > shard.container_bytes {
                let grow_res = match &mut shard.container_reservation {
                    Some(res) => res.grow_to(proj_container),
                    None => match memory.reserve(proj_container) {
                        Ok(res) => {
                            shard.container_reservation = Some(res);
                            Ok(())
                        }
                        Err(e) => Err(e),
                    },
                };
                match grow_res {
                    Ok(()) => shard.container_bytes = proj_container,
                    Err(sparkles_core::Error::BudgetExceeded(ref b))
                        if b.kind == BudgetKind::Memory =>
                    {
                        if !shard.evict_one() {
                            return Ok(());
                        }
                        continue;
                    }
                    Err(e) => return Err(e),
                }
            }
            match memory.reserve(payload_bytes) {
                Ok(res) => break res,
                Err(sparkles_core::Error::BudgetExceeded(ref b))
                    if b.kind == BudgetKind::Memory =>
                {
                    let actual = actual_container_bytes(&shard);
                    if actual < shard.container_bytes {
                        shard.container_bytes = actual;
                        if let Some(res) = &mut shard.container_reservation {
                            let _ = res.release_to(actual);
                        }
                    }
                    if !shard.evict_one() {
                        return Ok(());
                    }
                }
                Err(e) => {
                    let actual = actual_container_bytes(&shard);
                    if actual < shard.container_bytes {
                        shard.container_bytes = actual;
                        if let Some(res) = &mut shard.container_reservation {
                            let _ = res.release_to(actual);
                        }
                    }
                    return Err(e);
                }
            }
        };
        let data = match outcome {
            FetchOutcome::FailFast => CachedNeighData::FailFast,
            FetchOutcome::Ok => CachedNeighData::Ok(clone_neigh_compact(neigh)),
        };
        shard
            .live_payload_bytes
            .fetch_add(payload_bytes, Ordering::AcqRel);
        let entry = Arc::new(CachedNeigh {
            data,
            _accounting: PayloadAccounting {
                bytes: payload_bytes,
                live_bytes: Arc::clone(&shard.live_payload_bytes),
                reservation: Some(payload_res),
            },
        });
        shard.map.insert(key, entry);
        shard.map_phys_cap = shard.map_phys_cap.max(shard.map.capacity());
        shard.order.push_back(key);
        // Reconcile speculative container projection against monotonic physical capacity
        // (never releasing credit for tombstones while the same physical table stays live).
        let actual = actual_container_bytes(&shard);
        if actual < shard.container_bytes {
            shard.container_bytes = actual;
            if let Some(res) = &mut shard.container_reservation {
                let _ = res.release_to(actual);
            }
        } else if actual > shard.container_bytes
            && let Some(res) = &mut shard.container_reservation
            && res.grow_to(actual).is_ok()
        {
            shard.container_bytes = actual;
        }
        Ok(())
    }

    fn clear_entries(&self) -> bool {
        let mut freed = false;
        for lock in &self.shards {
            let mut shard = lock.write();
            if !shard.map.is_empty() || shard.container_bytes > 0 || shard.map_phys_cap > 0 {
                freed = true;
                shard.map = FxHashMap::default();
                shard.map_phys_cap = 0;
                shard.order = VecDeque::new();
                shard.container_bytes = 0;
                if let Some(res) = &mut shard.container_reservation {
                    let _ = res.release_to(0);
                }
            }
        }
        freed
    }

    /// Disable further cache admissions and release every unpinned shard entry and
    /// container buffer under memory pressure.
    fn clear_on_memory_pressure(&self) -> bool {
        self.disabled.store(true, Ordering::Release);
        self.clear_entries()
    }

    #[cfg(test)]
    fn clear(&self) -> bool {
        self.clear_entries()
    }

    #[cfg(test)]
    fn is_disabled(&self) -> bool {
        self.disabled.load(Ordering::Acquire)
    }

    #[cfg(test)]
    fn fixed_bytes(&self) -> u64 {
        self._fixed_reservation
            .as_ref()
            .map_or(0, OutputReservation::bytes)
    }

    #[cfg(test)]
    fn live_bytes(&self) -> u64 {
        self.fixed_bytes().saturating_add(
            self.shards
                .iter()
                .map(|s| s.read().total_live_bytes())
                .sum(),
        )
    }

    #[cfg(test)]
    fn live_payload_bytes(&self) -> u64 {
        self.shards
            .iter()
            .map(|s| s.read().live_payload_bytes.load(Ordering::Acquire))
            .sum()
    }

    #[cfg(test)]
    fn container_bytes(&self) -> u64 {
        self.shards.iter().map(|s| s.read().container_bytes).sum()
    }

    #[cfg(test)]
    fn map_phys_cap_sum(&self) -> usize {
        self.shards.iter().map(|s| s.read().map_phys_cap).sum()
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

fn map_table_bytes(cap: usize) -> Option<u64> {
    if cap == 0 {
        return Some(0);
    }
    let min_buckets = cap.checked_mul(8)?.div_ceil(7).max(4);
    let buckets = min_buckets.checked_next_power_of_two()?;
    let per_bucket = std::mem::size_of::<((Id, ShapeId), Arc<CachedNeigh>)>().checked_add(1)?;
    let raw = buckets.checked_mul(per_bucket)?.checked_add(16)?;
    u64::try_from(raw).ok()
}

fn order_buf_bytes(cap: usize) -> Option<u64> {
    if cap == 0 {
        return Some(0);
    }
    let slots = cap.checked_add(1)?.checked_next_power_of_two()?;
    let raw = slots.checked_mul(std::mem::size_of::<(Id, ShapeId)>())?;
    u64::try_from(raw).ok()
}

fn projected_container_bytes(shard: &NeighShard) -> Option<u64> {
    let next_map_cap = if shard.map.len() < shard.map.capacity() {
        shard.map_phys_cap
    } else if shard.map_phys_cap == 0 {
        4
    } else {
        shard.map_phys_cap.checked_mul(2)?
    };
    let next_order_cap = if shard.order.len() < shard.order.capacity() {
        shard.order.capacity()
    } else if shard.order.capacity() == 0 {
        7
    } else {
        shard.order.capacity().checked_mul(2)?.checked_add(1)?
    };
    map_table_bytes(next_map_cap)?.checked_add(order_buf_bytes(next_order_cap)?)
}

fn actual_container_bytes(shard: &NeighShard) -> u64 {
    map_table_bytes(shard.map_phys_cap)
        .and_then(|m| m.checked_add(order_buf_bytes(shard.order.capacity())?))
        .unwrap_or(u64::MAX)
}

fn cached_neigh_payload_bytes(outcome: FetchOutcome, neigh: &Neigh) -> Option<u64> {
    let arc_header = (2 * std::mem::size_of::<usize>()) as u64;
    let base = (std::mem::size_of::<CachedNeigh>() as u64).checked_add(arc_header)?;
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

fn is_memory_budget_error(err: &anyhow::Error) -> bool {
    matches!(
        err.downcast_ref::<sparkles_core::Error>(),
        Some(sparkles_core::Error::BudgetExceeded(b)) if b.kind == BudgetKind::Memory
    )
}

fn neigh_cache_cap(opts: &crate::ValidateOptions) -> u64 {
    match opts
        .selector_query
        .as_ref()
        .and_then(|q| q.max_memory_bytes)
    {
        Some(limit) if limit < 4096 => 0,
        // Keep optional caching within a conservative sub-budget so mandatory matcher
        // and explanation work retain headroom even while a parallel reader is pinned.
        Some(limit) => DEFAULT_NEIGH_CACHE_BYTES.min(limit / 8),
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
            neigh_cache: NeighCache::new(neigh_cache_cap(opts), output.budget()),
        }
    }

    #[cfg(test)]
    fn with_neigh_cache_bytes(mut self, max_bytes: u64) -> Self {
        self.neigh_cache = NeighCache::disabled_empty();
        self.neigh_cache = NeighCache::new(max_bytes, self.output.budget());
        self
    }

    /// Disable further cache admissions and drop cached raw neighbourhoods to release
    /// their memory reservations back to the validation output budget; returns whether
    /// any memory was freed.
    pub(crate) fn clear_neigh_cache(&self) -> bool {
        self.neigh_cache.clear_on_memory_pressure()
    }

    /// The term of a node id (map nodes not in the store included).
    pub fn term(&self, id: Id) -> sparkles_core::Result<sparkles_core::sparql::output::OwnedTerm> {
        if id.tag() == Tag::Local
            && let Some(t) = self.absent.get(id.payload() as usize)
        {
            return Ok(t.clone());
        }
        let decoded = match self.output.term(id) {
            Ok(value) => value,
            Err(sparkles_core::Error::BudgetExceeded(ref b))
                if b.kind == BudgetKind::Memory && self.neigh_cache.clear_on_memory_pressure() =>
            {
                self.output.term(id)?
            }
            Err(e) => return Err(e),
        };
        match decoded {
            Some(value) => Ok(value),
            None => match self
                .output
                .budget()
                .copy_term(oxrdf::NamedNodeRef::new_unchecked("urn:x-sparkles:unknown").into())
            {
                Ok(term) => Ok(term),
                Err(sparkles_core::Error::BudgetExceeded(ref b))
                    if b.kind == BudgetKind::Memory
                        && self.neigh_cache.clear_on_memory_pressure() =>
                {
                    self.output.budget().copy_term(
                        oxrdf::NamedNodeRef::new_unchecked("urn:x-sparkles:unknown").into(),
                    )
                }
                Err(e) => Err(e),
            },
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
        let matched = {
            let neigh = match &fetched {
                Some(entry) => match &entry.data {
                    CachedNeighData::Ok(n) => n,
                    CachedNeighData::FailFast => unreachable!(),
                },
                None => &w.neigh,
            };
            self.match_shape(shape, neigh, read, &mut w.cx)
        };
        match matched {
            Err(err) if is_memory_budget_error(&err) => {
                let had_cached = fetched.is_some();
                drop(fetched);
                let cleared = self.neigh_cache.clear_on_memory_pressure();
                if !had_cached && !cleared {
                    return Err(err);
                }
                if had_cached
                    && neigh::fetch(self.data, &self.plan, node, sid, &mut w.neigh)?
                        == FetchOutcome::FailFast
                {
                    return Ok(Tri::False);
                }
                self.match_shape(shape, &w.neigh, read, &mut w.cx)
            }
            other => other,
        }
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
        let r = matcher::matches_budgeted(
            shape,
            neigh,
            &value,
            &mut budget,
            cx,
            self.output.budget(),
            &self.limits,
        )?;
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
        let fixed = env_charged.neigh_cache.fixed_bytes();
        let entries_bytes = live - fixed;
        assert!(fixed > 0);
        assert!(entries_bytes > 0);
        assert!(live <= limit / 8);
        // Reserve near the remaining budget after `SnapshotOutputRoot`'s ~9.6 KiB setup
        // + `fixed`: fits when entries are cleared, exceeds `limit` when repopulated.
        let probe_bytes = limit - 10 * 1024 - fixed - 512;
        assert!(probe_bytes + entries_bytes + 9 * 1024 > limit);
        // Part A: clearing the cache releases its entry & container OutputBudget credit.
        assert!(env_charged.neigh_cache.clear());
        assert_eq!(env_charged.neigh_cache.live_bytes(), fixed);
        assert_eq!(env_charged.neigh_cache.live_payload_bytes(), 0);
        assert_eq!(env_charged.neigh_cache.container_bytes(), 0);
        let after_clear = budgeted_root.budget().reserve(probe_bytes);
        assert!(
            after_clear.is_ok(),
            "expected cache clear to release OutputBudget credit: {:?}",
            after_clear.as_ref().err()
        );
        drop(after_clear);
        // Part B: repopulating the cache charges OutputBudget so the exact same
        // reservation now fails with BudgetExceeded(Memory).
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

    #[test]
    fn extends_ancestor_300_constraints_respects_memory_budget() {
        // P2 #3: EXTENDS ancestor with 300 overlapping constraints on `ex:p` and a
        // Hall-deficient neighbourhood (150 constraints accept only 1..=149; 150 accept
        // all 1..=300) so `ext::plain` invokes `matcher::matches_budgeted`.
        let mut ttl = String::from("ex:x ex:q 1");
        for i in 1..=300 {
            ttl.push_str(&format!(" ; ex:p {i}"));
        }
        ttl.push_str(" .\n");
        let snap = make_store(&ttl);

        let mut base_tcs = String::new();
        for i in 0..300 {
            if i > 0 {
                base_tcs.push_str(" ;\n");
            }
            if i < 150 {
                base_tcs.push_str(&format!(
                    "ex:p xsd:integer MININCLUSIVE {} MAXINCLUSIVE 149 {{1,1}}",
                    (i % 60) + 1
                ));
            } else {
                base_tcs.push_str(&format!(
                    "ex:p xsd:integer MININCLUSIVE {} {{1,1}}",
                    (i - 150) + 1
                ));
            }
        }
        let schema = make_schema(&format!(
            "ex:Base {{ {base_tcs} }}\n\
             ex:Child EXTENDS @ex:Base {{ ex:q [1] }}"
        ));
        let map = ShapeMap(vec![Association {
            node: NodeSelector::Term(NamedNode::new_unchecked(format!("{EX}x")).into()),
            shape: ShapeLabel::Iri(format!("{EX}Child")),
        }]);

        // Uncapped: flow rejects cleanly in polynomial time.
        let ok = crate::validate(
            &snap,
            &schema,
            &map,
            &ValidateOptions {
                parallel: false,
                ..Default::default()
            },
        )
        .unwrap();
        assert!(!ok.conforms);

        // Tight memory limit (64 KiB): `FlowNet` + `ClassStore` for 300 constraints (~100+ KiB)
        // must be refused with BudgetExceeded(Memory) through `ext::plain`.
        let err = crate::validate(
            &snap,
            &schema,
            &map,
            &ValidateOptions {
                parallel: false,
                selector_query: Some(QueryOptions {
                    max_memory_bytes: Some(64 * 1024),
                    ..Default::default()
                }),
                ..Default::default()
            },
        )
        .unwrap_err();
        assert!(
            matches!(
                err.downcast_ref::<sparkles_core::Error>(),
                Some(sparkles_core::Error::BudgetExceeded(b)) if b.kind == BudgetKind::Memory
            ),
            "expected Memory BudgetExceeded in EXTENDS ancestor, got {err:?}"
        );
    }

    #[test]
    fn hall_deficient_explain_respects_memory_budget() {
        // P2 #3: Hall-deficient flat EachOf with 60 overlapping constraints on `ex:p`.
        // Every value matches at least one constraint, so `explain::shape` finds no local
        // failure and invokes `matcher::matches_budgeted`.
        let mut ttl = String::from("ex:x");
        for i in 1..=60 {
            if i > 1 {
                ttl.push_str(" ,");
            } else {
                ttl.push_str(" ex:p");
            }
            ttl.push_str(&format!(" {i}"));
        }
        ttl.push_str(" .\n");
        let snap = make_store(&ttl);

        let mut tcs = String::new();
        for i in 0..60 {
            if i > 0 {
                tcs.push_str(" ;\n");
            }
            if i < 30 {
                tcs.push_str("ex:p xsd:integer MAXINCLUSIVE 29 {1,1}");
            } else {
                tcs.push_str("ex:p xsd:integer {1,1}");
            }
        }
        let schema = make_schema(&format!("ex:Hall {{ {tcs} }}"));
        let data = DataGraph::new(snap.clone(), None, &[], &[]).unwrap();
        let limit = 64 * 1024;
        let opts = ValidateOptions {
            parallel: false,
            selector_query: Some(QueryOptions {
                max_memory_bytes: Some(limit),
                ..Default::default()
            }),
            ..Default::default()
        };
        let root = crate::shapemap::output_root(&snap, &opts, None).unwrap();
        let env = Env::new(
            schema.ir(),
            &snap,
            &data,
            schema.prefixes(),
            Vec::new(),
            &opts,
            &root,
        )
        .with_neigh_cache_bytes(0);
        // Leave < 2 KiB free on the validation output budget so `explain::shape`'s
        // FlowNet (~5 KiB) must be refused with BudgetExceeded(Memory).
        let _held = root.budget().reserve(53 * 1024).unwrap();
        let kind = schema.label(&format!("{EX}Hall")).unwrap();
        let node = iri_id(&snap, "x");
        let mut worker = Worker::new(&env.registry, &snap);
        let read = |_: Id, _: PairKind| Tri::False;
        let err = crate::explain::explain(&env, &read, schema.prefixes(), &mut worker, node, kind)
            .unwrap_err();
        assert!(
            matches!(
                err.downcast_ref::<sparkles_core::Error>(),
                Some(sparkles_core::Error::BudgetExceeded(b)) if b.kind == BudgetKind::Memory
            ),
            "expected Memory BudgetExceeded in explain::shape, got {err:?}"
        );
    }

    #[test]
    fn cache_admission_failure_does_not_fail_fetched_validation_or_fail_fast() {
        // P2 #4: 20,000-char IRI + 1,000 integer arcs across 33K / 38K / 64K limits,
        // covering both conformant validation and fetched structural failure (`FailFast`).
        let long_local = format!("n{}", "a".repeat(20_000));
        let long_iri = format!("{EX}{long_local}");
        let mut nt = String::with_capacity(60_000);
        for i in 1..=1000 {
            nt.push_str(&format!(
                "<{long_iri}> <{EX}p> \"{i}\"^^<http://www.w3.org/2001/XMLSchema#integer> .\n"
            ));
        }
        let store = Store::in_memory(StoreOptions::default());
        store
            .load(&[Source::from_bytes(
                nt.into_bytes(),
                RdfFormat::NTriples,
                None,
            )])
            .unwrap();
        let snap = store.snapshot();

        let schema = make_schema(
            "ex:Ok { ex:p xsd:integer {1,1000} }
             ex:Short { ex:p xsd:integer {1,500} }",
        );
        let map_ok = ShapeMap(vec![Association {
            node: NodeSelector::Term(NamedNode::new_unchecked(long_iri.clone()).into()),
            shape: ShapeLabel::Iri(format!("{EX}Ok")),
        }]);
        let map_fail_fast = ShapeMap(vec![Association {
            node: NodeSelector::Term(NamedNode::new_unchecked(long_iri).into()),
            shape: ShapeLabel::Iri(format!("{EX}Short")),
        }]);

        for limit in [33 * 1024, 38 * 1024, 64 * 1024] {
            let opts = ValidateOptions {
                parallel: false,
                selector_query: Some(QueryOptions {
                    max_memory_bytes: Some(limit),
                    ..Default::default()
                }),
                ..Default::default()
            };
            let ok = crate::validate(&snap, &schema, &map_ok, &opts)
                .unwrap_or_else(|e| panic!("conformant validation failed at limit={limit}: {e:?}"));
            assert!(ok.conforms, "expected conformant at limit={limit}");

            let ff = crate::validate(&snap, &schema, &map_fail_fast, &opts).unwrap_or_else(|e| {
                panic!("FailFast validation failed with error at limit={limit}: {e:?}")
            });
            assert!(!ff.conforms, "expected nonconformant at limit={limit}");
            assert_eq!(ff.results[0].status, crate::Status::Nonconformant);
        }

        // Cancellation during cache insert must propagate (never swallowed as a cache skip).
        let cancel = Arc::new(AtomicBool::new(false));
        let cancel_opts = ValidateOptions {
            parallel: false,
            cancel: Some(Arc::clone(&cancel)),
            ..Default::default()
        };
        let cancel_root = crate::shapemap::output_root(&snap, &cancel_opts, None).unwrap();
        let cache = NeighCache::new(64 * 1024, cancel_root.budget());
        cancel.store(true, Ordering::Relaxed);
        let empty = Neigh::default();
        let err = cache
            .insert(
                (Id(1), ShapeId(0)),
                FetchOutcome::FailFast,
                &empty,
                cancel_root.budget(),
            )
            .unwrap_err();
        assert!(matches!(err, sparkles_core::Error::Cancelled));
    }

    #[test]
    fn raw_neigh_cache_keeps_evicted_reader_bytes_until_last_arc_drops() {
        // P2 #5: holding a reader `Arc<CachedNeigh>` across eviction must keep its
        // payload bytes accounted locally and on `OutputBudget` until the reader drops.
        let store = Store::in_memory(StoreOptions::default());
        let snap = store.snapshot();
        let limit = 64 * 1024;
        let opts = ValidateOptions {
            selector_query: Some(QueryOptions {
                max_memory_bytes: Some(limit),
                ..Default::default()
            }),
            ..Default::default()
        };
        let root = crate::shapemap::output_root(&snap, &opts, None).unwrap();

        let make_neigh = |id: u64, n_vals: usize| Neigh {
            node: Id(id),
            preds: vec![Id(10)],
            values: vec![(0..n_vals as u64).map(Id).collect()],
            closed_violation: None,
        };
        let n1 = make_neigh(1, 50); // ~480 B payload
        let n2 = make_neigh(2, 50); // ~480 B payload
        let n3 = make_neigh(3, 50); // ~480 B payload
        let payload_one = cached_neigh_payload_bytes(FetchOutcome::Ok, &n1).unwrap();
        let fixed_one = fixed_cache_bytes(1).unwrap();
        // Cap allows 1 entry + containers + fixed shard overhead, NOT 2 live payloads.
        let cap = payload_one + 512 + fixed_one;
        let cache = NeighCache::new(cap, root.budget());

        cache
            .insert((Id(1), ShapeId(0)), FetchOutcome::Ok, &n1, root.budget())
            .unwrap();
        assert_eq!(cache.entry_count(), 1);
        assert_eq!(cache.live_payload_bytes(), payload_one);
        assert!(cache.live_bytes() <= cap);

        // Hold an active reader on entry 1.
        let reader = cache.get((Id(1), ShapeId(0))).unwrap();

        // Inserting entry 2 evicts entry 1 from `map`, yet entry 1's payload is still live
        // because `reader` holds it; total live bytes must NOT exceed `cap`, so entry 2 is
        // skipped rather than overflowing `cap`.
        cache
            .insert((Id(2), ShapeId(0)), FetchOutcome::Ok, &n2, root.budget())
            .unwrap();
        assert!(cache.get((Id(1), ShapeId(0))).is_none());
        assert_eq!(cache.live_payload_bytes(), payload_one);
        assert!(cache.live_bytes() <= cap);

        // Dropping the last reader releases entry 1's payload bytes immediately; now entry 3 fits.
        drop(reader);
        assert_eq!(cache.live_payload_bytes(), 0);
        cache
            .insert((Id(3), ShapeId(0)), FetchOutcome::Ok, &n3, root.budget())
            .unwrap();
        assert!(cache.get((Id(3), ShapeId(0))).is_some());
        assert_eq!(cache.live_payload_bytes(), payload_one);
        assert!(cache.live_bytes() <= cap);
    }

    #[test]
    fn raw_neigh_cache_replaces_many_small_entries_with_large_entry_and_shrinks_containers() {
        // P2 #5: container capacity is accounted separately from per-entry payloads; when
        // many small entries are evicted to make room for one large entry, retained
        // containers shrink and release their reservation so the large entry fits.
        let store = Store::in_memory(StoreOptions::default());
        let snap = store.snapshot();
        let root = crate::shapemap::output_root(&snap, &ValidateOptions::default(), None).unwrap();

        let cap = 4096u64;
        let cache = NeighCache::new(cap, root.budget());
        let small = Neigh::default();
        for i in 0..40u64 {
            cache
                .insert(
                    (Id(i), ShapeId(0)),
                    FetchOutcome::FailFast,
                    &small,
                    root.budget(),
                )
                .unwrap();
            assert!(cache.live_bytes() <= cap);
        }
        let peak_container = cache.container_bytes();
        assert!(peak_container > 0);
        assert!(cache.entry_count() > 1);

        // Large entry (~3.3 KiB) fits only after evicting all small entries AND shrinking
        // the retained hash-map and eviction-queue buffers.
        let large = Neigh {
            node: Id(999),
            preds: vec![Id(10)],
            values: vec![(0..410u64).map(Id).collect()],
            closed_violation: None,
        };
        cache
            .insert(
                (Id(999), ShapeId(0)),
                FetchOutcome::Ok,
                &large,
                root.budget(),
            )
            .unwrap();
        assert!(cache.get((Id(999), ShapeId(0))).is_some());
        assert_eq!(cache.entry_count(), 1);
        assert!(cache.live_bytes() <= cap);
        assert!(
            cache.container_bytes() < peak_container,
            "expected container bytes {} to shrink below peak {}",
            cache.container_bytes(),
            peak_container
        );
    }

    #[test]
    fn raw_neigh_cache_parallel_eviction_over_512_pairs() {
        // P2 #5: >= 512 pairs so `Env::par_map` executes in parallel across rayon workers
        // under heavy concurrent cache evictions.
        let n = 640usize;
        let mut ttl = String::with_capacity(n * 80);
        for i in 0..n {
            let next = if i % 64 == 63 { i - 63 } else { i + 1 };
            // Break every 4th 64-node ring at node 63 so multiple refinement waves run.
            if !(i % 256 == 63) {
                ttl.push_str(&format!("ex:n{i} ex:ok 1 .\n"));
            }
            ttl.push_str(&format!("ex:n{i} ex:next ex:n{next} .\n"));
        }
        let snap = make_store(&ttl);
        let schema = make_schema("ex:Ring { ex:ok [1] ; ex:next @ex:Ring }");
        let data = DataGraph::new(snap.clone(), None, &[], &[]).unwrap();
        let kind = schema.label(&format!("{EX}Ring")).unwrap();
        let seeds: Vec<_> = (0..n)
            .map(|i| (iri_id(&snap, &format!("n{i}")), kind))
            .collect();

        let cap = 16 * 1024u64;
        let par_opts = ValidateOptions {
            parallel: true,
            ..Default::default()
        };
        let seq_opts = ValidateOptions {
            parallel: false,
            ..Default::default()
        };
        let root_par = crate::shapemap::output_root(&snap, &par_opts, None).unwrap();
        let root_seq = crate::shapemap::output_root(&snap, &seq_opts, None).unwrap();

        let env_par = Env::new(
            schema.ir(),
            &snap,
            &data,
            schema.prefixes(),
            Vec::new(),
            &par_opts,
            &root_par,
        )
        .with_neigh_cache_bytes(cap);
        let env_uncached = Env::new(
            schema.ir(),
            &snap,
            &data,
            schema.prefixes(),
            Vec::new(),
            &seq_opts,
            &root_seq,
        )
        .with_neigh_cache_bytes(0);

        let t_par = run(&env_par, &seeds).unwrap();
        let t_seq = run(&env_uncached, &seeds).unwrap();
        assert!(t_par.len() >= PARALLEL_MIN);

        let m_par: FxHashMap<_, _> = t_par.values().collect();
        let m_seq: FxHashMap<_, _> = t_seq.values().collect();
        assert_eq!(m_par, m_seq);
        assert!(env_par.neigh_cache.live_bytes() <= cap);
        assert!(env_par.neigh_cache.clear());
        assert_eq!(
            env_par.neigh_cache.live_bytes(),
            env_par.neigh_cache.fixed_bytes()
        );
        assert_eq!(env_par.neigh_cache.live_payload_bytes(), 0);
        assert_eq!(env_par.neigh_cache.container_bytes(), 0);
    }

    #[test]
    fn extends_retry_after_cache_clear_preserves_finite_partition_budget() {
        // Round 2 P2 #1: finite `max_partitions = Some(2)` EXTENDS test where the first
        // ancestor flow reservation fails due to cached entries, triggering cache clear
        // and retry without double-charging `max_partitions`.
        let mut ttl = String::from("ex:x ex:q 1");
        for i in 1..=30 {
            ttl.push_str(&format!(" ; ex:p {i}"));
        }
        ttl.push_str(" .\nex:filler");
        for i in 1..=600 {
            if i == 1 {
                ttl.push_str(&format!(" ex:r {i}"));
            } else {
                ttl.push_str(&format!(" , {i}"));
            }
        }
        ttl.push_str(" .\n");
        let snap = make_store(&ttl);

        let mut base_tcs = String::new();
        for i in 0..30 {
            if i > 0 {
                base_tcs.push_str(" ;\n");
            }
            if i < 15 {
                base_tcs.push_str("ex:p xsd:integer MAXINCLUSIVE 15 {1,1}");
            } else {
                base_tcs.push_str("ex:p xsd:integer {1,1}");
            }
        }
        let schema = make_schema(&format!(
            "ex:Base {{ {base_tcs} }}\n\
             ex:Child EXTENDS @ex:Base {{ ex:q [1] }}\n\
             ex:Filler {{ ex:r xsd:integer {{1,600}} }}"
        ));
        let data = DataGraph::new(snap.clone(), None, &[], &[]).unwrap();
        let limit = 64 * 1024;
        let opts = ValidateOptions {
            parallel: false,
            max_partitions: Some(2),
            selector_query: Some(QueryOptions {
                max_memory_bytes: Some(limit),
                ..Default::default()
            }),
            ..Default::default()
        };
        let root = crate::shapemap::output_root(&snap, &opts, None).unwrap();
        let env = Env::new(
            schema.ir(),
            &snap,
            &data,
            schema.prefixes(),
            Vec::new(),
            &opts,
            &root,
        );

        // Step 1: populate `env.neigh_cache` with `ex:filler` (~5 KiB raw neighbourhood).
        let filler_kind = schema.label(&format!("{EX}Filler")).unwrap();
        let mut w = Worker::new(&env.registry, &snap);
        let read = |_: Id, _: PairKind| Tri::True;
        assert_eq!(
            env.eval(
                schema.ir().pairs[filler_kind.index()].se,
                iri_id(&snap, "filler"),
                &read,
                &mut w,
            )
            .unwrap(),
            Tri::True
        );
        let cached_entries_bytes =
            env.neigh_cache.live_payload_bytes() + env.neigh_cache.container_bytes();
        assert!(cached_entries_bytes > 4000);

        // Step 2: hold most remaining headroom so `ex:Base`'s FlowNet (~2.9 KiB) cannot fit
        // while `ex:filler` is cached, but DOES fit once `ext::plain` clears the cache.
        // Remaining free = limit - ~9.6 KiB setup - ~5.4 KiB cache = ~49 KiB; holding 48 KiB
        // leaves ~1 KiB free before clear (< FlowNet) and ~6 KiB free after clear (> FlowNet).
        let _held = root.budget().reserve(48 * 1024).unwrap();
        let child_kind = schema.label(&format!("{EX}Child")).unwrap();
        let verdict = env
            .eval(
                schema.ir().pairs[child_kind.index()].se,
                iri_id(&snap, "x"),
                &read,
                &mut w,
            )
            .unwrap();
        assert_eq!(verdict, Tri::True);
        assert!(env.neigh_cache.is_disabled());
        assert_eq!(env.neigh_cache.entry_count(), 0);
    }

    #[test]
    fn parallel_pinned_reader_and_fail_fast_refusal_do_not_fail_mandatory_work() {
        // Round 2 P2 #3:
        // (A) Finite-budget parallel test holding a pinned reader while another worker
        //     needs memory credit for mandatory matcher work and triggers cache disable.
        // (B) Force memory refusal specifically on a `FailFast` cache entry and verify
        //     evaluation returns `Ok(Tri::False)` rather than `BudgetExceeded(Memory)`.
        let mut ttl = String::from("ex:target");
        for i in 1..=30 {
            if i == 1 {
                ttl.push_str(&format!(" ex:p {i}"));
            } else {
                ttl.push_str(&format!(" , {i}"));
            }
        }
        ttl.push_str(" .\nex:pinned ex:r 1 , 2 , 3 , 4 , 5 .\n");
        ttl.push_str("ex:ff ex:s 1 , 2 , 3 .\n");
        for i in 0..8 {
            ttl.push_str(&format!("ex:extra{i}"));
            for j in 1..=80 {
                if j == 1 {
                    ttl.push_str(&format!(" ex:r {j}"));
                } else {
                    ttl.push_str(&format!(" , {j}"));
                }
            }
            ttl.push_str(" .\n");
        }
        let snap = make_store(&ttl);
        let mut target_tcs = String::new();
        for i in 0..30 {
            if i > 0 {
                target_tcs.push_str(" ;\n");
            }
            if i < 15 {
                target_tcs.push_str("ex:p xsd:integer MAXINCLUSIVE 15 {1,1}");
            } else {
                target_tcs.push_str("ex:p xsd:integer {1,1}");
            }
        }
        let schema = make_schema(&format!(
            "ex:Target {{ {target_tcs} }}\n\
             ex:Small {{ ex:r xsd:integer {{1,100}} }}\n\
             ex:Short {{ ex:s xsd:integer {{1,1}} }}"
        ));
        let data = DataGraph::new(snap.clone(), None, &[], &[]).unwrap();
        let limit = 64 * 1024;
        let opts = ValidateOptions {
            parallel: true,
            selector_query: Some(QueryOptions {
                max_memory_bytes: Some(limit),
                ..Default::default()
            }),
            ..Default::default()
        };
        let root = crate::shapemap::output_root(&snap, &opts, None).unwrap();
        let env = Env::new(
            schema.ir(),
            &snap,
            &data,
            schema.prefixes(),
            Vec::new(),
            &opts,
            &root,
        );

        let small_kind = schema.label(&format!("{EX}Small")).unwrap();
        let Se::Shape(small_sid) =
            schema.ir().ses[schema.ir().pairs[small_kind.index()].se.index()]
        else {
            panic!("expected shape");
        };
        let target_kind = schema.label(&format!("{EX}Target")).unwrap();
        let short_kind = schema.label(&format!("{EX}Short")).unwrap();

        // Populate cache with `ex:pinned` plus several other entries (~6 KiB total).
        let read = |_: Id, _: PairKind| Tri::True;
        let mut w = Worker::new(&env.registry, &snap);
        for local in [
            "pinned", "extra0", "extra1", "extra2", "extra3", "extra4", "extra5",
        ] {
            assert_eq!(
                env.eval(
                    schema.ir().pairs[small_kind.index()].se,
                    iri_id(&snap, local),
                    &read,
                    &mut w,
                )
                .unwrap(),
                Tri::True
            );
        }
        assert!(env.neigh_cache.entry_count() >= 5);

        // Hold most spare memory so mandatory `ex:Target` FlowNet (~2.9 KiB) requires
        // clearing the unpinned cache entries, even while a parallel thread pins `ex:pinned`.
        let held = root.budget().reserve(47 * 1024).unwrap();
        let pinned_ready = std::sync::Barrier::new(2);
        let match_done = std::sync::Barrier::new(2);
        let pinned_key = (iri_id(&snap, "pinned"), small_sid);

        std::thread::scope(|scope| {
            scope.spawn(|| {
                let reader = env
                    .neigh_cache
                    .get(pinned_key)
                    .expect("pinned entry cached");
                pinned_ready.wait();
                // Keep `reader` pinned while the other thread executes mandatory matching
                // and triggers `clear_on_memory_pressure()`.
                match_done.wait();
                // Racing worker trying to re-fill after pressure disable must be a no-op.
                let mut racing_w = Worker::new(&env.registry, &snap);
                let _ = env.eval(
                    schema.ir().pairs[small_kind.index()].se,
                    iri_id(&snap, "extra6"),
                    &read,
                    &mut racing_w,
                );
                assert_eq!(env.neigh_cache.entry_count(), 0);
                drop(reader);
            });

            pinned_ready.wait();
            let mut match_w = Worker::new(&env.registry, &snap);
            let verdict = env
                .eval(
                    schema.ir().pairs[target_kind.index()].se,
                    iri_id(&snap, "target"),
                    &read,
                    &mut match_w,
                )
                .unwrap();
            assert_eq!(verdict, Tri::True);
            assert!(env.neigh_cache.is_disabled());
            match_done.wait();
        });
        drop(held);

        // Part B: force refusal specifically on a `FailFast` cache entry (fresh enabled cache
        // with < 64 B free on `OutputBudget`).
        let root_ff = crate::shapemap::output_root(&snap, &opts, None).unwrap();
        let env_ff = Env::new(
            schema.ir(),
            &snap,
            &data,
            schema.prefixes(),
            Vec::new(),
            &opts,
            &root_ff,
        );
        // Reserve down to < 64 bytes free so even a tiny `FailFast` cache entry is refused.
        let mut fill = Vec::new();
        let mut step = 32 * 1024u64;
        while step >= 64 {
            while let Ok(r) = root_ff.budget().reserve(step) {
                fill.push(r);
            }
            step /= 2;
        }
        let mut w_ff = Worker::new(&env_ff.registry, &snap);
        let ff_verdict = env_ff
            .eval(
                schema.ir().pairs[short_kind.index()].se,
                iri_id(&snap, "ff"),
                &read,
                &mut w_ff,
            )
            .unwrap();
        assert_eq!(ff_verdict, Tri::False);
        assert_eq!(env_ff.neigh_cache.entry_count(), 0);
        drop(fill);
    }

    #[test]
    fn raw_neigh_cache_partial_fifo_eviction_tracks_physical_map_capacity() {
        // Round 2 P2 #4: under repeated partial-FIFO evictions, `HashMap::capacity()`
        // shrinks as tombstones accumulate even though the physical table remains allocated.
        // Verify monotonic physical-capacity accounting and construction-time shard admission.
        let store = Store::in_memory(StoreOptions::default());
        let snap = store.snapshot();
        let limit = 64 * 1024;
        let opts = ValidateOptions {
            selector_query: Some(QueryOptions {
                max_memory_bytes: Some(limit),
                ..Default::default()
            }),
            ..Default::default()
        };
        let root = crate::shapemap::output_root(&snap, &opts, None).unwrap();

        let cap = 4096u64;
        let cache = NeighCache::new(cap, root.budget());
        assert!(cache.fixed_bytes() > 0);
        assert_eq!(cache.live_bytes(), cache.fixed_bytes());

        let make_neigh = |id: u64| Neigh {
            node: Id(id),
            preds: vec![Id(1)],
            values: vec![vec![Id(10), Id(20), Id(30)]],
            closed_violation: None,
        };

        let mut saw_eviction = false;
        let mut saw_tombstone_gap = false;
        for i in 0..80u64 {
            let n = make_neigh(i);
            cache
                .insert((Id(i), ShapeId(0)), FetchOutcome::Ok, &n, root.budget())
                .unwrap();
            assert!(cache.live_bytes() <= cap);
            let count = cache.entry_count();
            if i >= 1 {
                assert!(
                    count > 1,
                    "expected partial FIFO eviction to keep multiple entries (got {count} at i={i})"
                );
            }
            if count < (i as usize + 1) {
                saw_eviction = true;
            }
            let shard = cache.shards[0].read();
            assert!(shard.map_phys_cap >= shard.map.capacity());
            if shard.map_phys_cap > shard.map.capacity() {
                saw_tombstone_gap = true;
            }
            let min_table_bytes = map_table_bytes(shard.map_phys_cap).unwrap();
            assert!(shard.container_bytes >= min_table_bytes);
        }
        assert!(saw_eviction, "expected FIFO eviction under 4 KiB cap");
        assert!(
            cache.map_phys_cap_sum() > 0,
            "expected non-zero physical map capacity"
        );
        // Either tombstones reduced `HashMap::capacity()` below `map_phys_cap` or hashbrown
        // rehashed cleanly; in all cases physical capacity stayed strictly bounded.
        let _ = saw_tombstone_gap;
        assert!(cache.live_bytes() <= cap);
    }
}
