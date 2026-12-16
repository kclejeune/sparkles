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
use parking_lot::{Condvar, Mutex, RwLock};
use rayon::prelude::*;
use rustc_hash::{FxHashMap, FxHasher};
use sparkles_core::id::{Id, Tag};
use sparkles_core::sparql::output::{OutputBudget, OutputReservation};
use sparkles_core::store::Snapshot;
use sparkles_core::validation::DataGraph;
use sparkles_core::{Budget as Exceeded, BudgetKind};
use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::hash::{Hash, Hasher};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering};
use std::time::{Duration, Instant};

/// Pair states in the typing.
const UNDECIDED: u8 = 0;
const ALIVE: u8 = 1;
const TRUE: u8 = 2;
const FALSE: u8 = 3;

/// Evaluations between checks of the timeout and cancellation.
pub(crate) const CHECK_EVERY: usize = 32;
/// Pairs per parallel task, and the least pairs of a wave that run in parallel.
const CHUNK: usize = 256;
const PARALLEL_MIN: usize = 512;
const DISCOVERY_BATCH: usize = 8 * CHUNK;
/// Bound the transient dependency reads even without a caller memory limit.
const DEFAULT_PENDING_READ_BYTES: u64 = 64 * 1024 * 1024;

/// Default byte cap of the per-validation raw neighbourhood cache.
const DEFAULT_NEIGH_CACHE_BYTES: u64 = 16 * 1024 * 1024;
/// Number of shards when the cache cap is large enough to shard cleanly.
const NEIGH_CACHE_SHARDS: usize = 16;
/// Control-polling slice while waiting on in-flight pinned cache readers.
const READER_DRAIN_POLL_SLICE: Duration = Duration::from_millis(5);

/// A cached raw neighbourhood (store `Id`s only, never wave-dependent value verdicts).
enum CachedNeighData {
    FailFast,
    Ok(Neigh),
}

#[cfg(test)]
type PostWakeHook = (
    std::sync::mpsc::Sender<()>,
    std::sync::mpsc::Receiver<()>,
    Arc<AtomicBool>,
);

/// Shared reclamation generation and wake-up condvar for `NeighCache`.
struct ReaderDrain {
    reclaim_gen: AtomicU64,
    #[cfg(test)]
    wait_entries: AtomicU64,
    #[cfg(test)]
    post_wake_hook: Mutex<Option<PostWakeHook>>,
    mu: Mutex<()>,
    cv: Condvar,
}

impl ReaderDrain {
    fn new() -> Self {
        Self {
            reclaim_gen: AtomicU64::new(0),
            #[cfg(test)]
            wait_entries: AtomicU64::new(0),
            #[cfg(test)]
            post_wake_hook: Mutex::new(None),
            mu: Mutex::new(()),
            cv: Condvar::new(),
        }
    }

    #[inline]
    fn generation(&self) -> u64 {
        self.reclaim_gen.load(Ordering::Acquire)
    }

    fn notify_reclaimed(&self) {
        let _g = self.mu.lock();
        self.reclaim_gen.fetch_add(1, Ordering::AcqRel);
        self.cv.notify_all();
    }

    /// Atomically publish payload credit release: decrement `cache_live_bytes` and
    /// advance `reclaim_gen` under `self.mu` AFTER physical reservations have dropped so
    /// a failed reserver can never observe `live_payload_bytes == 0` with an old generation.
    fn notify_payload_released(&self, cache_live_bytes: &AtomicU64, bytes: u64) {
        let _g = self.mu.lock();
        cache_live_bytes.fetch_sub(bytes, Ordering::AcqRel);
        self.reclaim_gen.fetch_add(1, Ordering::AcqRel);
        self.cv.notify_all();
    }
}

/// Per-shard live payload counter whose `Arc` allocation retains its own `OutputReservation`
/// for the exact lifetime of the counter (even after `ShardTable` drops while pinned
/// `Arc<CachedNeigh>` readers still reference it).
struct ShardLiveBytes {
    bytes: AtomicU64,
    counter_bytes: u64,
    cache_counter_bytes: Arc<AtomicU64>,
    // Keep reservation last so credit releases only when the Arc allocation frees.
    _reservation: Option<OutputReservation>,
}

impl Drop for ShardLiveBytes {
    fn drop(&mut self) {
        drop(self._reservation.take());
        self.cache_counter_bytes
            .fetch_sub(self.counter_bytes, Ordering::Release);
    }
}

/// Physical payload accounting attached to the last `Arc<CachedNeigh>` owner.
struct PayloadAccounting {
    bytes: u64,
    shard_live_bytes: Option<Arc<ShardLiveBytes>>,
    cache_live_bytes: Arc<AtomicU64>,
    drain: Arc<ReaderDrain>,
    reservation: Option<OutputReservation>,
}

impl Drop for PayloadAccounting {
    fn drop(&mut self) {
        // `CachedNeigh::data` drops before `_accounting`; release payload credit and any
        // per-shard counter reservation before updating `cache_live_bytes` + `reclaim_gen`
        // atomically under `drain.mu` and waking waiters.
        drop(self.reservation.take());
        if let Some(shard_live) = self.shard_live_bytes.take() {
            shard_live.bytes.fetch_sub(self.bytes, Ordering::Release);
            drop(shard_live);
        }
        self.drain
            .notify_payload_released(&self.cache_live_bytes, self.bytes);
    }
}

struct CachedNeigh {
    data: CachedNeighData,
    // Keep accounting last so `data` drops before credit and local bytes are released.
    _accounting: PayloadAccounting,
}

static NEXT_NEIGH_CACHE_ID: AtomicU64 = AtomicU64::new(1);

/// Intrusive stack-frame node recording one borrowed `Arc<CachedNeigh>` on the current
/// thread. Never moved once linked into `LOCAL_PIN_HEAD`, immutable after creation, and
/// unlinked via `with_local_pin`'s drop guard before the stack frame exits.
struct LocalPinNode {
    cache_id: u64,
    prev: *const LocalPinNode,
}

thread_local! {
    /// Head of the current thread's intrusive stack of active `LocalPinNode`s
    /// (zero heap allocations, exact per-`cache_id` identity at arbitrary nesting depth).
    static LOCAL_PIN_HEAD: Cell<*const LocalPinNode> = const { Cell::new(std::ptr::null()) };
}

fn pin_list_contains(mut head: *const LocalPinNode, cache_id: u64) -> bool {
    while !head.is_null() {
        // SAFETY: Every `LocalPinNode` reachable from `LOCAL_PIN_HEAD` (or from a live
        // `WaitNode::pin_head` while `WAIT_GRAPH` is locked) lives on an active stack
        // frame and is immutable until after its drop guard unlinks it.
        let node = unsafe { &*head };
        if node.cache_id == cache_id {
            return true;
        }
        head = node.prev;
    }
    false
}

#[cfg(test)]
fn has_local_pin(cache_id: u64) -> bool {
    pin_list_contains(LOCAL_PIN_HEAD.with(Cell::get), cache_id)
}

#[cfg(test)]
fn local_pin_depth() -> usize {
    let mut head = LOCAL_PIN_HEAD.with(Cell::get);
    let mut depth = 0usize;
    while !head.is_null() {
        // SAFETY: `LOCAL_PIN_HEAD` only points to live stack-allocated `LocalPinNode`s.
        let node = unsafe { &*head };
        depth += 1;
        head = node.prev;
    }
    depth
}

/// Run `f` with `cache_id` linked onto the current thread's stack-allocated pin list.
/// Guarantees zero heap allocation, no moves after linking, and panic-safe unlinking
/// before the stack node goes out of scope.
fn with_local_pin<R>(cache_id: u64, f: impl FnOnce() -> R) -> R {
    struct UnlinkGuard {
        prev: *const LocalPinNode,
    }
    impl Drop for UnlinkGuard {
        fn drop(&mut self) {
            LOCAL_PIN_HEAD.with(|head| head.set(self.prev));
        }
    }
    let prev = LOCAL_PIN_HEAD.with(Cell::get);
    let node = LocalPinNode { cache_id, prev };
    let node_ptr: *const LocalPinNode = &node;
    LOCAL_PIN_HEAD.with(|head| head.set(node_ptr));
    // Declared AFTER `node` so `_unlink` always restores `LOCAL_PIN_HEAD` before `node` drops.
    let _unlink = UnlinkGuard { prev };
    f()
}

/// Stack-allocated node representing one thread blocked in `wait_for_reader_release`
/// waiting for `waiting_for` while holding the `LocalPinNode` chain rooted at `pin_head`.
/// Linked into `WAIT_GRAPH` only on the cold memory-pressure wait path and unlinked before
/// the stack frame exits.
struct WaitNode {
    waiting_for: u64,
    /// Pointer to the target cache's `ReaderDrain::reclaim_gen` atomic. Valid for the
    /// entire duration this `WaitNode` is linked in `WAIT_GRAPH`, because the waiting
    /// thread keeps `self.drain: Arc<ReaderDrain>` live across `wait_for_reader_release`.
    target_gen: *const AtomicU64,
    /// Target cache's `reclaim_gen` snapshot when this wait started.
    observed_gen: u64,
    pin_head: *const LocalPinNode,
    next: Cell<*const WaitNode>,
    visit_epoch: Cell<u64>,
    bfs_next: Cell<*const WaitNode>,
    bfs_parent: Cell<*const WaitNode>,
}

impl WaitNode {
    /// Returns `true` when the target cache has already advanced its reclamation
    /// generation since this wait started, meaning this waiter is already satisfied
    /// (merely awaiting wakeup and unlink) and its stale edge cannot block a cycle.
    #[inline]
    fn is_satisfied(&self) -> bool {
        // SAFETY: `self.target_gen` points to `ReaderDrain::reclaim_gen` inside the
        // waiting thread's live `Arc<ReaderDrain>`, which outlives `WaitNode`'s presence
        // in `WAIT_GRAPH`.
        unsafe { (*self.target_gen).load(Ordering::Acquire) != self.observed_gen }
    }
}

/// Process-global intrusive wait-for graph protected by `WAIT_GRAPH` mutex (touched only
/// on the cold memory-pressure wait path, zero heap allocation). Detects both same-cache
/// self-cycles and arbitrary N-thread cross-cache wait cycles.
struct WaitGraph {
    head: *const WaitNode,
    epoch: u64,
}

// SAFETY: `WaitGraph` is only ever accessed while holding `WAIT_GRAPH`, and every
// `WaitNode` plus its thread's immutable `LocalPinNode` chain and target `ReaderDrain`
// remain live until the owner removes the node under `WAIT_GRAPH`.
unsafe impl Send for WaitGraph {}

static WAIT_GRAPH: Mutex<WaitGraph> = Mutex::new(WaitGraph {
    head: std::ptr::null(),
    epoch: 0,
});

#[cfg(test)]
type AfterHopHook = (
    u64,
    std::sync::mpsc::Sender<()>,
    std::sync::mpsc::Receiver<()>,
    Arc<AtomicBool>,
);

#[cfg(test)]
static AFTER_HOP_HOOK: Mutex<Option<AfterHopHook>> = Mutex::new(None);

impl WaitGraph {
    fn unlink(&mut self, target: *const WaitNode) {
        if std::ptr::eq(self.head, target) {
            // SAFETY: `target` is live on the caller's stack while `WAIT_GRAPH` is locked.
            self.head = unsafe { (*target).next.get() };
            return;
        }
        let mut cur = self.head;
        while !cur.is_null() {
            // SAFETY: Every linked `WaitNode` is live on its owner's stack under `WAIT_GRAPH`.
            let next = unsafe { (*cur).next.get() };
            if std::ptr::eq(next, target) {
                // SAFETY: `target` and `cur` are both live linked `WaitNode`s while `WAIT_GRAPH` is locked.
                let after = unsafe { (*target).next.get() };
                // SAFETY: `cur` is a live linked `WaitNode` under `WAIT_GRAPH` and `next` is a `Cell`.
                unsafe { (*cur).next.set(after) };
                return;
            }
            cur = next;
        }
    }

    /// Would adding a wait edge from a thread holding `caller_pins` to `target_cache`
    /// form a directed wait-for cycle with currently blocked threads?
    fn would_deadlock(&mut self, target_cache: u64, caller_pins: *const LocalPinNode) -> bool {
        if pin_list_contains(caller_pins, target_cache) {
            return true;
        }
        if caller_pins.is_null() {
            // A thread holding no pins cannot close any cycle in the wait-for graph.
            return false;
        }
        // Each restart occurs only when a linked `WaitNode` transitions monotonically from
        // unsatisfied to satisfied while `WAIT_GRAPH` is locked, so restarts are strictly
        // bounded by the finite number of currently linked wait nodes.
        'search: loop {
            self.epoch = self.epoch.wrapping_add(1);
            if self.epoch == 0 {
                self.epoch = 1;
            }
            let epoch = self.epoch;
            let mut stack_head: *const WaitNode = std::ptr::null();

            let mut cur = self.head;
            while !cur.is_null() {
                // SAFETY: Every linked `WaitNode` and its `pin_head` are live under `WAIT_GRAPH`.
                let node = unsafe { &*cur };
                if !node.is_satisfied() && pin_list_contains(node.pin_head, target_cache) {
                    node.visit_epoch.set(epoch);
                    node.bfs_parent.set(std::ptr::null());
                    node.bfs_next.set(stack_head);
                    stack_head = cur;
                }
                cur = node.next.get();
            }

            while !stack_head.is_null() {
                let popped_ptr = stack_head;
                // SAFETY: `popped_ptr` is a live `WaitNode` protected by `WAIT_GRAPH`.
                let popped = unsafe { &*popped_ptr };
                stack_head = popped.bfs_next.get();
                if popped.is_satisfied() {
                    continue;
                }
                let next_cache = popped.waiting_for;
                if pin_list_contains(caller_pins, next_cache) {
                    // Revalidate every `WaitNode` along the discovered cycle path before
                    // rejecting so a concurrent credit release on an intermediate hop
                    // cannot cause a false deadlock refusal.
                    let mut path_live = true;
                    let mut back = popped_ptr;
                    while !back.is_null() {
                        // SAFETY: Every node on the `bfs_parent` chain is live under `WAIT_GRAPH`.
                        let step = unsafe { &*back };
                        if step.is_satisfied() {
                            path_live = false;
                            break;
                        }
                        back = step.bfs_parent.get();
                    }
                    if path_live {
                        return true;
                    }
                    continue 'search;
                }
                let mut scan = self.head;
                while !scan.is_null() {
                    // SAFETY: Every linked `WaitNode` in `self.head` is live while `WAIT_GRAPH` is locked.
                    let candidate = unsafe { &*scan };
                    if candidate.visit_epoch.get() != epoch
                        && !candidate.is_satisfied()
                        && pin_list_contains(candidate.pin_head, next_cache)
                    {
                        candidate.visit_epoch.set(epoch);
                        candidate.bfs_parent.set(popped_ptr);
                        candidate.bfs_next.set(stack_head);
                        stack_head = scan;
                    }
                    scan = candidate.next.get();
                }
                #[cfg(test)]
                {
                    let hook = {
                        let mut slot = AFTER_HOP_HOOK.lock();
                        if slot.as_ref().is_some_and(|(id, ..)| *id == next_cache) {
                            slot.take()
                        } else {
                            None
                        }
                    };
                    if let Some((_, hit_tx, resume_rx, resumed_cleanly)) = hook {
                        let _ = hit_tx.send(());
                        if resume_rx.recv_timeout(Duration::from_secs(5)).is_ok() {
                            resumed_cleanly.store(true, Ordering::Release);
                        }
                    }
                }
            }
            return false;
        }
    }

    #[cfg(test)]
    fn contains_cache(&self, cache_id: u64) -> bool {
        let mut cur = self.head;
        while !cur.is_null() {
            // SAFETY: Every linked `WaitNode` is live on its owner's stack under `WAIT_GRAPH`.
            let node = unsafe { &*cur };
            if node.waiting_for == cache_id || pin_list_contains(node.pin_head, cache_id) {
                return true;
            }
            cur = node.next.get();
        }
        false
    }

    #[cfg(test)]
    fn has_waiter_for(&self, waiting_for: u64) -> bool {
        let mut cur = self.head;
        while !cur.is_null() {
            // SAFETY: Every linked `WaitNode` is live on its owner's stack under `WAIT_GRAPH`.
            let node = unsafe { &*cur };
            if node.waiting_for == waiting_for {
                return true;
            }
            cur = node.next.get();
        }
        false
    }
}

struct NeighShard {
    map: FxHashMap<(Id, ShapeId), Arc<CachedNeigh>>,
    /// Monotonic physical capacity high-water mark of the current `map` allocation;
    /// unlike `HashMap::capacity()`, this does not shrink as tombstones accumulate, and
    /// only drops when `map` is replaced or physically shrunk via `shrink_to_fit`.
    map_phys_cap: usize,
    /// Upper bound on tombstones created since `map` was last allocated or resized.
    /// Since hashbrown preserves `growth_left >= capacity - (len + tombstones)`,
    /// `len + map_tombstones >= capacity` conservatively detects every tombstone-triggered
    /// rehash before `map.insert` mutates the table.
    map_tombstones: usize,
    order: VecDeque<(Id, ShapeId)>,
    /// Live payload bytes held by entries in `map` plus any evicted entries still held
    /// by active `Arc<CachedNeigh>` readers.
    live_payload_bytes: Arc<ShardLiveBytes>,
    /// Admitted bytes for retained `map` and `order` container storage.
    container_bytes: u64,
    // Keep container reservation last so `map` and `order` drop before credit is released.
    container_reservation: Option<OutputReservation>,
}

impl NeighShard {
    fn new(live_payload_bytes: Arc<ShardLiveBytes>) -> Self {
        Self {
            map: FxHashMap::default(),
            map_phys_cap: 0,
            map_tombstones: 0,
            order: VecDeque::new(),
            live_payload_bytes,
            container_bytes: 0,
            container_reservation: None,
        }
    }
    fn admit_container_peak(
        &mut self,
        peak: u64,
        memory: &OutputBudget,
    ) -> sparkles_core::Result<bool> {
        if peak <= self.container_bytes {
            return Ok(true);
        }
        let grow_res = match &mut self.container_reservation {
            Some(res) => res.grow_to(peak),
            None => match memory.reserve(peak) {
                Ok(res) => {
                    self.container_reservation = Some(res);
                    Ok(())
                }
                Err(e) => Err(e),
            },
        };
        match grow_res {
            Ok(()) => {
                self.container_bytes = peak;
                Ok(true)
            }
            Err(sparkles_core::Error::BudgetExceeded(ref b)) if b.kind == BudgetKind::Memory => {
                Ok(false)
            }
            Err(e) => Err(e),
        }
    }

    fn release_container_to_actual(&mut self) {
        let actual = actual_container_bytes(self);
        if actual < self.container_bytes {
            self.container_bytes = actual;
            if let Some(res) = &mut self.container_reservation {
                let _ = res.release_to(actual);
            }
        }
    }

    fn shrink_containers_if_sparse(
        &mut self,
        memory: &OutputBudget,
        shard_cap: u64,
    ) -> sparkles_core::Result<()> {
        if self.map.is_empty() {
            let mut shrank = false;
            if self.map_phys_cap > 0 {
                self.map = FxHashMap::default();
                self.map_phys_cap = 0;
                self.map_tombstones = 0;
                shrank = true;
            }
            if self.order.capacity() > 0 {
                self.order = VecDeque::new();
                shrank = true;
            }
            if shrank {
                self.container_bytes = 0;
                if let Some(res) = &mut self.container_reservation {
                    let _ = res.release_to(0);
                }
            }
            return Ok(());
        }
        // Nonempty `shrink_to_fit()` allocates the replacement backing while the old
        // backing is still live, so pre-admit `old + replacement` before mutating and
        // release the old backing only after `shrink_to_fit()` completes.
        if self.map_phys_cap >= 16 && self.map.len() * 4 <= self.map_phys_cap {
            let cur_actual = actual_container_bytes(self);
            let live_payload = self.live_payload_bytes.bytes.load(Ordering::Acquire);
            if let Some(repl_map) = map_table_bytes(self.map.len())
                && let Some(peak) = cur_actual.checked_add(repl_map)
                && live_payload.saturating_add(peak) <= shard_cap
                && self.admit_container_peak(peak, memory)?
            {
                self.map.shrink_to_fit();
                self.map_phys_cap = self.map.capacity();
                self.map_tombstones = 0;
                self.release_container_to_actual();
            }
        }
        if self.order.capacity() >= 16 && self.order.len() * 4 <= self.order.capacity() {
            let cur_actual = actual_container_bytes(self);
            let live_payload = self.live_payload_bytes.bytes.load(Ordering::Acquire);
            if let Some(repl_order) = order_buf_bytes(self.order.len())
                && let Some(peak) = cur_actual.checked_add(repl_order)
                && live_payload.saturating_add(peak) <= shard_cap
                && self.admit_container_peak(peak, memory)?
            {
                self.order.shrink_to_fit();
                self.release_container_to_actual();
            }
        }
        Ok(())
    }

    fn evict_one(&mut self, memory: &OutputBudget, shard_cap: u64) -> sparkles_core::Result<bool> {
        let Some(old_key) = self.order.pop_front() else {
            return Ok(false);
        };
        if let Some(old) = self.map.remove(&old_key) {
            self.map_tombstones = self.map_tombstones.saturating_add(1);
            drop(old);
        }
        self.shrink_containers_if_sparse(memory, shard_cap)?;
        Ok(true)
    }
}

fn shard_array_bytes(num_shards: usize) -> Option<u64> {
    let shard_size = std::mem::size_of::<RwLock<NeighShard>>();
    u64::try_from(num_shards.checked_mul(shard_size)?).ok()
}

fn shard_counter_bytes() -> Option<u64> {
    let raw = 2usize
        .checked_mul(std::mem::size_of::<usize>())?
        .checked_add(std::mem::size_of::<ShardLiveBytes>())?;
    u64::try_from(raw).ok()
}

fn fixed_cache_bytes(num_shards: usize) -> Option<u64> {
    let array = shard_array_bytes(num_shards)?;
    let counters = shard_counter_bytes()?.checked_mul(u64::try_from(num_shards).ok()?)?;
    array.checked_add(counters)
}

/// Allocated shard array paired with its upfront `OutputBudget` reservation.
/// Dropped whenever the cache is empty or disabled under memory pressure so fixed
/// shard storage cannot block mandatory reservations.
struct ShardTable {
    shards: Vec<RwLock<NeighShard>>,
    // Keep the fixed shard-array reservation last so `shards` drops before credit releases.
    _fixed_reservation: OutputReservation,
}

/// Bounded, memory-charged cache of raw `(node, shape)` neighbourhoods shared across
/// discovery and refinement waves for one immutable snapshot validation.
struct NeighCache {
    id: u64,
    num_shards: usize,
    shard_array_bytes: u64,
    counter_bytes: u64,
    shard_cap: u64,
    table: RwLock<Option<ShardTable>>,
    /// Set once memory pressure forces a clear so racing parallel workers stop refilling
    /// the cache while mandatory matcher/explanation work retries.
    disabled: AtomicBool,
    /// Shared reclamation generation and condvar woken whenever table or pinned reader
    /// credit is released back to `OutputBudget`.
    drain: Arc<ReaderDrain>,
    /// Live payload bytes held by cached entries plus evicted entries still held by
    /// active `Arc<CachedNeigh>` readers.
    live_payload_bytes: Arc<AtomicU64>,
    /// Live `Arc<ShardLiveBytes>` counter bytes across the active table and any pinned
    /// readers still referencing a shard counter after the table dropped.
    live_counter_bytes: Arc<AtomicU64>,
    #[cfg(test)]
    hits: AtomicU64,
    #[cfg(test)]
    misses: AtomicU64,
}

impl NeighCache {
    fn disabled_empty() -> Self {
        Self {
            id: NEXT_NEIGH_CACHE_ID.fetch_add(1, Ordering::Relaxed),
            num_shards: 0,
            shard_array_bytes: 0,
            counter_bytes: 0,
            shard_cap: 0,
            table: RwLock::new(None),
            disabled: AtomicBool::new(true),
            drain: Arc::new(ReaderDrain::new()),
            live_payload_bytes: Arc::new(AtomicU64::new(0)),
            live_counter_bytes: Arc::new(AtomicU64::new(0)),
            #[cfg(test)]
            hits: AtomicU64::new(0),
            #[cfg(test)]
            misses: AtomicU64::new(0),
        }
    }

    fn new(max_bytes: u64) -> Self {
        if max_bytes == 0 {
            return Self::disabled_empty();
        }
        let num_shards = if max_bytes >= (NEIGH_CACHE_SHARDS as u64) * 4096 {
            NEIGH_CACHE_SHARDS
        } else {
            1
        };
        let (Some(array_bytes), Some(counter_bytes), Some(fixed_bytes)) = (
            shard_array_bytes(num_shards),
            shard_counter_bytes(),
            fixed_cache_bytes(num_shards),
        ) else {
            return Self::disabled_empty();
        };
        if fixed_bytes >= max_bytes {
            return Self::disabled_empty();
        }
        let usable = max_bytes - fixed_bytes;
        let shard_cap = usable / num_shards as u64;
        Self {
            id: NEXT_NEIGH_CACHE_ID.fetch_add(1, Ordering::Relaxed),
            num_shards,
            shard_array_bytes: array_bytes,
            counter_bytes,
            shard_cap,
            table: RwLock::new(None),
            disabled: AtomicBool::new(false),
            drain: Arc::new(ReaderDrain::new()),
            live_payload_bytes: Arc::new(AtomicU64::new(0)),
            live_counter_bytes: Arc::new(AtomicU64::new(0)),
            #[cfg(test)]
            hits: AtomicU64::new(0),
            #[cfg(test)]
            misses: AtomicU64::new(0),
        }
    }

    #[inline]
    fn id(&self) -> u64 {
        self.id
    }

    #[inline]
    fn shard_index(num_shards: usize, key: &(Id, ShapeId)) -> usize {
        if num_shards == 1 {
            return 0;
        }
        let mut h = FxHasher::default();
        key.hash(&mut h);
        (h.finish() as usize) & (num_shards - 1)
    }

    #[inline]
    fn reclaim_generation(&self) -> u64 {
        self.drain.generation()
    }

    fn ensure_table(
        &self,
        memory: &OutputBudget,
    ) -> sparkles_core::Result<Option<parking_lot::RwLockReadGuard<'_, Option<ShardTable>>>> {
        let read = self.table.read();
        if read.is_some() {
            return Ok(Some(read));
        }
        drop(read);
        let mut write = self.table.write();
        if self.disabled.load(Ordering::Acquire) || self.num_shards == 0 {
            return Ok(None);
        }
        if write.is_none() {
            let fixed_reservation = match memory.reserve(self.shard_array_bytes) {
                Ok(res) => res,
                Err(sparkles_core::Error::BudgetExceeded(ref b))
                    if b.kind == BudgetKind::Memory =>
                {
                    return Ok(None);
                }
                Err(e) => return Err(e),
            };
            let mut shards = Vec::with_capacity(self.num_shards);
            for _ in 0..self.num_shards {
                let counter_res = match memory.reserve(self.counter_bytes) {
                    Ok(res) => res,
                    Err(e) => {
                        // Roll back all partial reservations while still holding `write`
                        // and publish a reclamation generation so any concurrent mandatory
                        // worker that failed against our temporary hold retries cleanly.
                        drop(shards);
                        drop(fixed_reservation);
                        self.drain.notify_reclaimed();
                        return match e {
                            sparkles_core::Error::BudgetExceeded(ref b)
                                if b.kind == BudgetKind::Memory =>
                            {
                                Ok(None)
                            }
                            other => Err(other),
                        };
                    }
                };
                self.live_counter_bytes
                    .fetch_add(self.counter_bytes, Ordering::AcqRel);
                let live = Arc::new(ShardLiveBytes {
                    bytes: AtomicU64::new(0),
                    counter_bytes: self.counter_bytes,
                    cache_counter_bytes: Arc::clone(&self.live_counter_bytes),
                    _reservation: Some(counter_res),
                });
                shards.push(RwLock::new(NeighShard::new(live)));
            }
            *write = Some(ShardTable {
                shards,
                _fixed_reservation: fixed_reservation,
            });
        }
        Ok(Some(parking_lot::RwLockWriteGuard::downgrade(write)))
    }

    fn drop_table(&self) -> bool {
        // Hold the write guard across detachment, physical drop/credit release, and
        // `reclaim_gen` increment so concurrent callers cannot observe `None` with the
        // old generation before credit is actually released back to `OutputBudget`.
        let mut guard = self.table.write();
        if let Some(table) = guard.take() {
            drop(table);
            self.drain.notify_reclaimed();
            true
        } else {
            false
        }
    }

    fn drop_table_if_empty(&self) {
        if self.live_payload_bytes.load(Ordering::Acquire) != 0 {
            return;
        }
        let mut guard = self.table.write();
        let empty = guard.as_ref().is_some_and(|table| {
            table.shards.iter().all(|s| {
                let sh = s.read();
                sh.map.is_empty() && sh.container_bytes == 0 && sh.map_phys_cap == 0
            })
        });
        if empty && let Some(table) = guard.take() {
            drop(table);
            self.drain.notify_reclaimed();
        }
    }

    fn get(&self, key: (Id, ShapeId)) -> Option<Arc<CachedNeigh>> {
        if self.num_shards == 0 || self.disabled.load(Ordering::Acquire) {
            return None;
        }
        let guard = self.table.read();
        let hit = guard.as_ref().and_then(|table| {
            table.shards[Self::shard_index(table.shards.len(), &key)]
                .read()
                .map
                .get(&key)
                .cloned()
        });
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
        if self.num_shards == 0 || self.disabled.load(Ordering::Acquire) {
            return Ok(());
        }
        let Some(payload_bytes) = cached_neigh_payload_bytes(outcome, neigh) else {
            return Ok(());
        };
        if payload_bytes > self.shard_cap {
            return Ok(());
        }
        let Some(table_guard) = self.ensure_table(memory)? else {
            return Ok(());
        };
        let inserted = {
            let Some(table) = table_guard.as_ref() else {
                return Ok(());
            };
            let idx = Self::shard_index(table.shards.len(), &key);
            let mut shard = table.shards[idx].write();
            if self.disabled.load(Ordering::Acquire) || shard.map.contains_key(&key) {
                true
            } else {
                let mut payload_res_opt = None;
                loop {
                    let Some(peak_container) = projected_peak_container_bytes(&shard) else {
                        shard.release_container_to_actual();
                        break;
                    };
                    let live_payload = shard.live_payload_bytes.bytes.load(Ordering::Acquire);
                    let total_after = live_payload
                        .saturating_add(peak_container)
                        .saturating_add(payload_bytes);
                    if total_after > self.shard_cap {
                        shard.release_container_to_actual();
                        if !shard.evict_one(memory, self.shard_cap)? {
                            break;
                        }
                        continue;
                    }
                    if !shard.admit_container_peak(peak_container, memory)? {
                        shard.release_container_to_actual();
                        if !shard.evict_one(memory, self.shard_cap)? {
                            break;
                        }
                        continue;
                    }
                    match memory.reserve(payload_bytes) {
                        Ok(res) => {
                            payload_res_opt = Some(res);
                            break;
                        }
                        Err(sparkles_core::Error::BudgetExceeded(ref b))
                            if b.kind == BudgetKind::Memory =>
                        {
                            shard.release_container_to_actual();
                            if !shard.evict_one(memory, self.shard_cap)? {
                                break;
                            }
                        }
                        Err(e) => {
                            shard.release_container_to_actual();
                            return Err(e);
                        }
                    }
                }
                if let Some(payload_res) = payload_res_opt {
                    let data = match outcome {
                        FetchOutcome::FailFast => CachedNeighData::FailFast,
                        FetchOutcome::Ok => CachedNeighData::Ok(clone_neigh_compact(neigh)),
                    };
                    shard
                        .live_payload_bytes
                        .bytes
                        .fetch_add(payload_bytes, Ordering::AcqRel);
                    self.live_payload_bytes
                        .fetch_add(payload_bytes, Ordering::AcqRel);
                    let entry = Arc::new(CachedNeigh {
                        data,
                        _accounting: PayloadAccounting {
                            bytes: payload_bytes,
                            shard_live_bytes: Some(Arc::clone(&shard.live_payload_bytes)),
                            cache_live_bytes: Arc::clone(&self.live_payload_bytes),
                            drain: Arc::clone(&self.drain),
                            reservation: Some(payload_res),
                        },
                    });
                    let prev_map_cap = shard.map.capacity();
                    shard.map.insert(key, entry);
                    let post_map_cap = shard.map.capacity();
                    if post_map_cap != prev_map_cap {
                        shard.map_tombstones = 0;
                    }
                    shard.map_phys_cap = shard.map_phys_cap.max(post_map_cap);
                    shard.order.push_back(key);
                    // Release the transient old+replacement peak back down to steady-state
                    // physical container capacity now that rehash/resize completed.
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
                    true
                } else {
                    false
                }
            }
        };
        drop(table_guard);
        if !inserted {
            self.drop_table_if_empty();
        }
        Ok(())
    }

    /// Disable further cache admissions, drop the shard table (releasing every unpinned
    /// entry, container buffer, and fixed shard reservation), and report whether any
    /// cache memory was reclaimed by this call or concurrently since `gen_before`.
    fn reclaim_since(&self, gen_before: u64) -> bool {
        self.disabled.store(true, Ordering::Release);
        let freed_here = self.drop_table();
        freed_here || self.drain.generation() != gen_before
    }

    /// Wait cooperatively (polling `limits` and `memory` every slice) until an in-flight
    /// pinned `Arc<CachedNeigh>` reader releases credit (advancing `reclaim_gen`) or all
    /// pinned cache payloads have drained (`live_payload_bytes == 0`), so optional cache
    /// bytes never cause a false memory refusal while validation time remains.
    fn wait_for_reader_release(
        &self,
        gen_before: u64,
        limits: &Limits,
        memory: &OutputBudget,
    ) -> sparkles_core::Result<bool> {
        limits.check()?;
        memory.check()?;
        // Fast check under `drain.mu` before touching the global wait-graph mutex.
        {
            let _g = self.drain.mu.lock();
            if self.drain.generation() != gen_before {
                return Ok(true);
            }
            if self.live_payload_bytes.load(Ordering::Acquire) == 0 {
                return Ok(false);
            }
        }
        let caller_pins = LOCAL_PIN_HEAD.with(Cell::get);
        let wait_node = WaitNode {
            waiting_for: self.id,
            target_gen: &self.drain.reclaim_gen,
            observed_gen: gen_before,
            pin_head: caller_pins,
            next: Cell::new(std::ptr::null()),
            visit_epoch: Cell::new(0),
            bfs_next: Cell::new(std::ptr::null()),
            bfs_parent: Cell::new(std::ptr::null()),
        };
        let wait_ptr: *const WaitNode = &wait_node;
        {
            let mut graph = WAIT_GRAPH.lock();
            if graph.would_deadlock(self.id, caller_pins) {
                drop(graph);
                // Recheck our own target drain predicate before refusing: an independent
                // reader on `self` may have already released credit concurrently.
                if self.drain.generation() != gen_before {
                    return Ok(true);
                }
                // Waiting on `self.id` while holding `caller_pins` would form a self-cycle
                // or cross-cache wait cycle with currently blocked threads. Return
                // immediately so this call unwinds and releases its pins.
                return Ok(false);
            }
            wait_node.next.set(graph.head);
            graph.head = wait_ptr;
        }
        struct WaitUnlinkGuard {
            node: *const WaitNode,
        }
        impl Drop for WaitUnlinkGuard {
            fn drop(&mut self) {
                WAIT_GRAPH.lock().unlink(self.node);
            }
        }
        // Declared AFTER `wait_node` so it always unlinks before `wait_node` leaves the stack.
        let _unlink = WaitUnlinkGuard { node: wait_ptr };

        loop {
            limits.check()?;
            memory.check()?;
            let mut g = self.drain.mu.lock();
            if self.drain.generation() != gen_before {
                drop(g);
                #[cfg(test)]
                if let Some((arrived_tx, release_rx, released_cleanly)) =
                    self.drain.post_wake_hook.lock().take()
                {
                    let _ = arrived_tx.send(());
                    if release_rx.recv_timeout(Duration::from_secs(5)).is_ok() {
                        released_cleanly.store(true, Ordering::Release);
                    }
                }
                return Ok(true);
            }
            if self.live_payload_bytes.load(Ordering::Acquire) == 0 {
                return Ok(false);
            }
            #[cfg(test)]
            self.drain.wait_entries.fetch_add(1, Ordering::AcqRel);
            self.drain.cv.wait_for(&mut g, READER_DRAIN_POLL_SLICE);
        }
    }

    #[cfg(test)]
    fn wait_entries(&self) -> u64 {
        self.drain.wait_entries.load(Ordering::Acquire)
    }

    #[cfg(test)]
    fn install_post_wake_hook(
        &self,
        arrived_tx: std::sync::mpsc::Sender<()>,
        release_rx: std::sync::mpsc::Receiver<()>,
        released_cleanly: Arc<AtomicBool>,
    ) {
        *self.drain.post_wake_hook.lock() = Some((arrived_tx, release_rx, released_cleanly));
    }

    #[cfg(test)]
    fn clear(&self) -> bool {
        self.drop_table()
    }

    #[cfg(test)]
    fn is_disabled(&self) -> bool {
        self.disabled.load(Ordering::Acquire)
    }

    #[cfg(test)]
    fn table_array_bytes(&self) -> u64 {
        self.table
            .read()
            .as_ref()
            .map_or(0, |t| t._fixed_reservation.bytes())
    }

    #[cfg(test)]
    fn live_counter_bytes(&self) -> u64 {
        self.live_counter_bytes.load(Ordering::Acquire)
    }

    #[cfg(test)]
    fn fixed_bytes(&self) -> u64 {
        self.table_array_bytes()
            .saturating_add(self.live_counter_bytes())
    }

    #[cfg(test)]
    fn live_bytes(&self) -> u64 {
        let (array, containers) = self.table.read().as_ref().map_or((0u64, 0u64), |t| {
            let containers: u64 = t.shards.iter().map(|s| s.read().container_bytes).sum();
            (t._fixed_reservation.bytes(), containers)
        });
        array
            .saturating_add(self.live_counter_bytes())
            .saturating_add(containers)
            .saturating_add(self.live_payload_bytes.load(Ordering::Acquire))
    }

    #[cfg(test)]
    fn live_payload_bytes(&self) -> u64 {
        self.live_payload_bytes.load(Ordering::Acquire)
    }

    #[cfg(test)]
    fn container_bytes(&self) -> u64 {
        self.table.read().as_ref().map_or(0, |t| {
            t.shards.iter().map(|s| s.read().container_bytes).sum()
        })
    }

    #[cfg(test)]
    fn map_phys_cap_sum(&self) -> usize {
        self.table
            .read()
            .as_ref()
            .map_or(0, |t| t.shards.iter().map(|s| s.read().map_phys_cap).sum())
    }

    #[cfg(test)]
    fn entry_count(&self) -> usize {
        self.table
            .read()
            .as_ref()
            .map_or(0, |t| t.shards.iter().map(|s| s.read().map.len()).sum())
    }

    #[cfg(test)]
    fn shard0_metrics(&self) -> Option<(usize, usize, usize, usize, u64)> {
        self.table.read().as_ref().map(|t| {
            let s = t.shards[0].read();
            (
                s.map.len(),
                s.map.capacity(),
                s.map_phys_cap,
                s.map_tombstones,
                s.container_bytes,
            )
        })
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
    let min_buckets = if cap < 4 {
        4
    } else if cap < 8 {
        8
    } else {
        cap.checked_mul(8)?.div_ceil(7)
    };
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

/// Peak container bytes simultaneously allocated while inserting one entry into `shard`.
/// When `map` or `order` is at capacity (including tombstone-reduced `map.capacity()`),
/// pre-admits BOTH the live backing table and the replacement table simultaneously so
/// growth or tombstone-triggered rehashing never allocates beyond `OutputBudget`.
fn projected_peak_container_bytes(shard: &NeighShard) -> Option<u64> {
    let old_map = map_table_bytes(shard.map_phys_cap)?;
    let peak_map = if shard.map.len().saturating_add(shard.map_tombstones) < shard.map.capacity() {
        old_map
    } else {
        let next_map_cap = if shard.map_phys_cap == 0 {
            4
        } else {
            shard.map_phys_cap.checked_mul(2)?
        };
        old_map.checked_add(map_table_bytes(next_map_cap)?)?
    };
    let old_order = order_buf_bytes(shard.order.capacity())?;
    let peak_order = if shard.order.len() < shard.order.capacity() {
        old_order
    } else {
        let next_order_cap = if shard.order.capacity() == 0 {
            7
        } else {
            shard.order.capacity().checked_mul(2)?.checked_add(1)?
        };
        old_order.checked_add(order_buf_bytes(next_order_cap)?)?
    };
    peak_map.checked_add(peak_order)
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

fn is_dependency_memory_budget(kind: BudgetKind) -> bool {
    matches!(kind, BudgetKind::Memory | BudgetKind::ServerMemory)
}

fn is_dependency_memory_error(err: &anyhow::Error) -> bool {
    matches!(
        err.downcast_ref::<sparkles_core::Error>(),
        Some(sparkles_core::Error::BudgetExceeded(b)) if is_dependency_memory_budget(b.kind)
    )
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
    pending_read_bytes: u64,
    pub limits: Limits,
    pub parallel: bool,
    pub pool: Option<Arc<rayon::ThreadPool>>,
    /// per shape expression: no reference or shape below it, so it is evaluated at the
    /// value instead of through a pair
    pure: Vec<bool>,
    /// Address of the immutable `CompiledSchema::ir` that `compiled_flow_eligible` was
    /// derived from (`0` for raw `Env::new`). Rebinding `self.ir` to a different `&Ir`
    /// invalidates `compiled_flow_eligible` so matching falls back to lazy checked derivation.
    compiled_ir_addr: usize,
    /// Precomputed flow eligibility slice borrowed from `CompiledSchema` (zero validation-time
    /// walk or allocation); `None` when constructed via raw `Env::new`.
    compiled_flow_eligible: Option<&'a [bool]>,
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
            pending_read_bytes: opts
                .selector_query
                .as_ref()
                .and_then(|opts| opts.max_memory_bytes)
                .unwrap_or(DEFAULT_PENDING_READ_BYTES),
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
            compiled_ir_addr: 0,
            compiled_flow_eligible: None,
            ext_inverse: if ir.shapes.iter().any(|s| s.ext.is_some()) {
                Env::inverse_predicates(ir, snap)
            } else {
                Vec::new()
            },
            neigh_cache: NeighCache::new(neigh_cache_cap(opts)),
        }
    }

    /// Construct an [`Env`] bound to an immutable [`crate::CompiledSchema`], reusing its
    /// precomputed flow-eligibility slice with zero validation-time walk or allocation.
    pub(crate) fn from_compiled(
        schema: &'a crate::CompiledSchema,
        snap: &'a Arc<Snapshot>,
        data: &'a DataGraph,
        absent: Vec<sparkles_core::sparql::output::OwnedTerm>,
        opts: &crate::ValidateOptions,
        output: &'a sparkles_core::sparql::output::SnapshotOutputRoot,
    ) -> Env<'a> {
        let mut env = Env::new(
            schema.ir(),
            snap,
            data,
            schema.prefixes(),
            absent,
            opts,
            output,
        );
        env.compiled_ir_addr = std::ptr::from_ref(schema.ir()) as usize;
        env.compiled_flow_eligible = Some(schema.flow_eligible());
        env
    }

    #[cfg(test)]
    fn with_neigh_cache_bytes(mut self, max_bytes: u64) -> Self {
        self.neigh_cache = NeighCache::disabled_empty();
        self.neigh_cache = NeighCache::new(max_bytes);
        self
    }

    /// Return the precomputed flow-eligibility flag for `sid` when `self.ir` still points
    /// to the exact [`crate::CompiledSchema::ir`] this [`Env`] was constructed from;
    /// otherwise return `None` so matching derives eligibility lazily with control polling
    /// and memory admission.
    #[inline]
    pub(crate) fn precomputed_flat_each_of(&self, sid: ShapeId) -> Option<bool> {
        let flags = self.compiled_flow_eligible?;
        if std::ptr::from_ref(self.ir) as usize != self.compiled_ir_addr {
            return None;
        }
        flags.get(sid.index()).copied()
    }

    /// Snapshot the cache's reclamation generation before a mandatory memory reservation.
    #[inline]
    pub(crate) fn neigh_cache_reclaim_gen(&self) -> u64 {
        self.neigh_cache.reclaim_generation()
    }

    /// Disable and drain the optional neighbourhood cache on memory pressure; if no
    /// credit was released yet and in-flight pinned readers still hold cache bytes, wait
    /// cooperatively (with cancellation/deadline polling) until a reader releases credit
    /// or all pinned payloads drain.
    pub(crate) fn reclaim_or_wait_neigh_cache(
        &self,
        cache_gen: &mut u64,
    ) -> sparkles_core::Result<bool> {
        if self.neigh_cache.reclaim_since(*cache_gen) {
            *cache_gen = self.neigh_cache.reclaim_generation();
            return Ok(true);
        }
        if self.neigh_cache.wait_for_reader_release(
            *cache_gen,
            &self.limits,
            self.output.budget(),
        )? {
            *cache_gen = self.neigh_cache.reclaim_generation();
            return Ok(true);
        }
        Ok(false)
    }

    /// Reserve mandatory dependency storage after reclaiming any optional cache credit.
    fn reserve_dependencies(&self, bytes: u64) -> sparkles_core::Result<OutputReservation> {
        let mut cache_gen = self.neigh_cache_reclaim_gen();
        loop {
            match self.output.budget().reserve(bytes) {
                Err(sparkles_core::Error::BudgetExceeded(b))
                    if is_dependency_memory_budget(b.kind) =>
                {
                    if !self.reclaim_or_wait_neigh_cache(&mut cache_gen)? {
                        return Err(sparkles_core::Error::BudgetExceeded(b));
                    }
                }
                result => return result,
            }
        }
    }

    /// The term of a node id (map nodes not in the store included).
    pub fn term(&self, id: Id) -> sparkles_core::Result<sparkles_core::sparql::output::OwnedTerm> {
        if id.tag() == Tag::Local
            && let Some(t) = self.absent.get(id.payload() as usize)
        {
            return Ok(t.clone());
        }
        let mut cache_gen = self.neigh_cache.reclaim_generation();
        let decoded = loop {
            match self.output.term(id) {
                Ok(value) => break value,
                Err(sparkles_core::Error::BudgetExceeded(ref b))
                    if b.kind == BudgetKind::Memory =>
                {
                    if !self.reclaim_or_wait_neigh_cache(&mut cache_gen)? {
                        return Err(sparkles_core::Error::BudgetExceeded(*b));
                    }
                }
                Err(e) => return Err(e),
            }
        };
        decoded.ok_or_else(|| sparkles_core::Error::invalid("missing ShEx typing term"))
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
        let flat_each_of = self.precomputed_flat_each_of(sid);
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
        let mut cache_gen = self.neigh_cache.reclaim_generation();
        let matched = match &fetched {
            Some(entry) => match &entry.data {
                CachedNeighData::Ok(n) => with_local_pin(self.neigh_cache.id(), || {
                    self.match_shape(shape, flat_each_of, n, read, &mut w.cx)
                }),
                CachedNeighData::FailFast => unreachable!(),
            },
            None => self.match_shape(shape, flat_each_of, &w.neigh, read, &mut w.cx),
        };
        match matched {
            Err(err) if is_memory_budget_error(&err) => {
                let had_cached = fetched.is_some();
                drop(fetched);
                let reclaimed = self.reclaim_or_wait_neigh_cache(&mut cache_gen)?;
                if !had_cached && !reclaimed {
                    return Err(err);
                }
                if had_cached
                    && neigh::fetch(self.data, &self.plan, node, sid, &mut w.neigh)?
                        == FetchOutcome::FailFast
                {
                    return Ok(Tri::False);
                }
                loop {
                    match self.match_shape(shape, flat_each_of, &w.neigh, read, &mut w.cx) {
                        Ok(t) => return Ok(t),
                        Err(retry_err) if is_memory_budget_error(&retry_err) => {
                            if !self.reclaim_or_wait_neigh_cache(&mut cache_gen)? {
                                return Err(retry_err);
                            }
                        }
                        Err(retry_err) => return Err(retry_err),
                    }
                }
            }
            other => other,
        }
    }

    fn match_shape(
        &self,
        shape: &crate::ir::ShapeIr,
        flat_each_of: Option<bool>,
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
            flat_each_of,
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
    fn decided(&self, index: usize) -> Option<bool> {
        match self.state[index].load(Ordering::Relaxed) {
            TRUE => Some(true),
            FALSE => Some(false),
            _ => None,
        }
    }

    fn intern(&mut self, pair: (Id, PairKind), pair_limit: usize) -> anyhow::Result<u32> {
        if let Some(&i) = self.index.get(&pair) {
            return Ok(i);
        }
        let n = self.pairs.len();
        if n >= pair_limit {
            return Err(work_limit(pair_limit as u64, n as u64 + 1).into());
        }
        // The exclusive end of a frontier also fits in u32.
        let i = n as u32;
        self.index.insert(pair, i);
        self.pairs.push(pair);
        self.state.push(AtomicU8::new(UNDECIDED));
        Ok(i)
    }
}

fn work_limit(limit: u64, requested: u64) -> sparkles_core::Error {
    sparkles_core::Error::BudgetExceeded(Exceeded {
        kind: BudgetKind::ValidationWork,
        limit,
        requested,
    })
}

fn edge_offset(start: u32, additional: usize, limit: u32) -> sparkles_core::Result<u32> {
    let end = u64::from(start).saturating_add(additional as u64);
    if end > u64::from(limit) {
        return Err(work_limit(u64::from(limit), end));
    }
    Ok(end as u32)
}

pub(crate) fn allocation_bytes<T>(len: usize) -> sparkles_core::Result<u64> {
    let bytes = (len as u64).saturating_mul(size_of::<T>() as u64);
    if bytes > isize::MAX as u64 {
        return Err(sparkles_core::Error::BudgetExceeded(Exceeded {
            kind: BudgetKind::Memory,
            limit: isize::MAX as u64,
            requested: bytes,
        }));
    }
    Ok(bytes)
}

/// Graph arrays and pending reads keep their allocated capacity admitted until dropped.
pub(crate) struct AdmittedVec<T, R = OutputReservation> {
    pub(crate) values: Vec<T>,
    _reservation: Option<R>,
}

impl<T, R> Default for AdmittedVec<T, R> {
    fn default() -> Self {
        Self {
            values: Vec::new(),
            _reservation: None,
        }
    }
}

impl<T, R> AdmittedVec<T, R> {
    fn reserve<E: From<sparkles_core::Error>>(
        &mut self,
        len: usize,
        admit: impl FnOnce(u64) -> Result<R, E>,
    ) -> Result<(), E> {
        let capacity = self.values.capacity();
        if len > capacity {
            let capacity = len.max(capacity.saturating_mul(2)).max(4);
            // A moving reallocation can keep the old buffer live until the copy.
            let reservation = admit(allocation_bytes::<T>(capacity)?)?;
            self.values.reserve_exact(capacity - self.values.len());
            self._reservation = Some(reservation);
        }
        Ok(())
    }

    pub(crate) fn push<E: From<sparkles_core::Error>>(
        &mut self,
        value: T,
        admit: impl FnOnce(u64) -> Result<R, E>,
    ) -> Result<(), E> {
        self.reserve(self.values.len() + 1, admit)?;
        self.values.push(value);
        Ok(())
    }
}

struct PendingReads {
    used: AtomicU64,
    limit: u64,
}

/// Shrink the batch after its private scratch allowance is exhausted.
#[derive(Debug, thiserror::Error)]
#[error("pending dependency read allowance exhausted")]
struct PendingReadLimit;

impl PendingReads {
    fn reserve(&self, bytes: u64) -> Result<PendingReservation<'_>, PendingReadLimit> {
        self.used
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |used| {
                used.checked_add(bytes).filter(|&next| next <= self.limit)
            })
            .map_err(|_| PendingReadLimit)?;
        Ok(PendingReservation {
            pending: self,
            bytes,
        })
    }
}

struct PendingReservation<'a> {
    pending: &'a PendingReads,
    bytes: u64,
}

impl Drop for PendingReservation<'_> {
    fn drop(&mut self) {
        self.pending.used.fetch_sub(self.bytes, Ordering::Relaxed);
    }
}

/// The pairs each pair read, in forward CSR order.
struct Dependencies {
    starts: AdmittedVec<u32>,
    edges: AdmittedVec<u32>,
    edge_limit: u32,
}

/// A batch admits transient reads separately from the retained graph. A singleton
/// needs no batch allowance. Its edges can reference existing pairs, but only
/// distinct new pairs can use the remaining slots in the typing.
#[derive(Clone, Copy)]
enum DiscoveryReads<'a> {
    Batch(&'a PendingReads),
    Single {
        start: u32,
        limit: u32,
        pair_limit: usize,
    },
}

type ReadBuffer<'a> =
    AdmittedVec<(Id, PairKind), (OutputReservation, Option<PendingReservation<'a>>)>;
type DiscoveryResult<'a> = (Tri, ReadBuffer<'a>, bool);

#[cfg(test)]
thread_local! {
    static SINGLE_READ_PEAK: Cell<u64> = const { Cell::new(0) };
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
    run_fixed_with_edge_limit(env, seeds, fixed, u32::MAX)
}

fn run_fixed_with_edge_limit(
    env: &Env<'_>,
    seeds: &[(Id, PairKind)],
    fixed: Option<&Fixed<'_>>,
    edge_limit: u32,
) -> anyhow::Result<Typing> {
    let pair_limit = env.max_pairs.unwrap_or(usize::MAX).min(u32::MAX as usize);
    let mut t = Typing {
        index: FxHashMap::default(),
        pairs: Vec::new(),
        state: Vec::new(),
        always_false: Vec::new(),
        waves: Vec::new(),
        evaluations: 0,
    };
    for (i, &s) in seeds.iter().enumerate() {
        if i.is_multiple_of(CHECK_EVERY) {
            env.limits.check()?;
        }
        t.intern(s, pair_limit)?;
    }
    let mut graph = Dependencies {
        starts: AdmittedVec::default(),
        edges: AdmittedVec::default(),
        edge_limit,
    };
    graph
        .starts
        .push(0, |bytes| env.reserve_dependencies(bytes))?;
    discover(env, &mut t, &mut graph, fixed, pair_limit)?;
    refine(env, &mut t, graph, fixed)?;
    Ok(t)
}

/// Evaluate a single row against the view of the typing at the start of its wave.
fn discover_row<'a>(
    env: &Env<'_>,
    t: &Typing,
    i: usize,
    wave: &std::ops::Range<usize>,
    fixed: Option<&Fixed<'_>>,
    admission: DiscoveryReads<'a>,
    worker: &mut Worker<'_>,
) -> anyhow::Result<DiscoveryResult<'a>> {
    let (node, kind) = t.pairs[i];
    let (remaining_edges, remaining_pairs) = match admission {
        DiscoveryReads::Batch(_) => (usize::MAX, usize::MAX),
        DiscoveryReads::Single {
            start,
            limit,
            pair_limit,
        } => ((limit - start) as usize, pair_limit - t.len()),
    };
    loop {
        let mut cache_gen = env.neigh_cache_reclaim_gen();
        let reads = RefCell::new((ReadBuffer::default(), 0, None::<anyhow::Error>));
        let new_pairs = Cell::new(0);
        let definite = Cell::new(false);
        let read = |n: Id, k: PairKind| {
            let index = t.get(n, k).map(|i| i as usize);
            let value = match index {
                Some(i) if i < wave.start => t.decided(i),
                Some(i) if i < wave.end => None,
                _ => fixed.and_then(|f| f(n, k)),
            };
            if let Some(b) = value {
                definite.set(true);
                return Tri::from(b);
            }
            let (reads, sorted, error) = &mut *reads.borrow_mut();
            let pair = (n, k);
            if error.is_some() || reads.values.last() == Some(&pair) {
                return Tri::Unknown;
            }
            let len = reads.values.len();
            let single = matches!(admission, DiscoveryReads::Single { .. });
            let new = single && index.is_none();
            // A repeat in the sorted prefix needs no compaction, even with no
            // pair slots left and more existing pairs appended since the sort.
            if reads.values[..*sorted].binary_search(&pair).is_ok() {
                return Tri::Unknown;
            }
            if *sorted < len
                && (len == reads.values.capacity()
                    || len == remaining_edges
                    || (new && new_pairs.get() == remaining_pairs))
            {
                // The unsorted suffix may contain repeats. Return their tentative
                // pair slots before testing either bound or growing the buffer.
                reads.values.sort_unstable();
                reads.values.dedup_by(|a, b| {
                    if a != b {
                        return false;
                    }
                    if single && t.get(a.0, a.1).is_none() {
                        new_pairs.set(new_pairs.get() - 1);
                    }
                    true
                });
                *sorted = reads.values.len();
                if reads.values.binary_search(&pair).is_ok() {
                    return Tri::Unknown;
                }
            }
            if let DiscoveryReads::Single {
                limit, pair_limit, ..
            } = admission
            {
                let exceeded = if reads.values.len() == remaining_edges {
                    Some(u64::from(limit))
                } else if new && new_pairs.get() == remaining_pairs {
                    Some(pair_limit as u64)
                } else {
                    None
                };
                if let Some(limit) = exceeded {
                    *error = Some(work_limit(limit, limit + 1).into());
                    return Tri::Unknown;
                }
            }
            if new {
                new_pairs.set(new_pairs.get() + 1);
            }
            if let Err(e) = reads.push(pair, |bytes| -> anyhow::Result<_> {
                #[cfg(test)]
                if matches!(admission, DiscoveryReads::Single { .. }) {
                    SINGLE_READ_PEAK.set(SINGLE_READ_PEAK.get().max(bytes));
                }
                let pending = match admission {
                    DiscoveryReads::Batch(pending) => Some(pending.reserve(bytes)?),
                    DiscoveryReads::Single { .. } => None,
                };
                let memory = env.output.budget().reserve(bytes)?;
                Ok((memory, pending))
            }) {
                *error = Some(e);
            }
            Tri::Unknown
        };
        let verdict = env.eval(env.ir.pairs[kind.index()].se, node, &read, worker)?;
        let (reads, _, error) = reads.into_inner();
        env.limits.check()?;
        if error.is_some() {
            // A deferred work refusal can suppress later budget reservations.
            env.output.budget().check()?;
        }
        if verdict != Tri::Unknown {
            if let Some(error) = error
                && !error.is::<PendingReadLimit>()
                && !is_dependency_memory_error(&error)
                && !matches!(
                    error.downcast_ref::<sparkles_core::Error>(),
                    Some(sparkles_core::Error::BudgetExceeded(b))
                        if b.kind == BudgetKind::ValidationWork
                )
            {
                return Err(error);
            }
            return Ok((
                verdict,
                ReadBuffer::default(),
                verdict == Tri::False && !definite.get(),
            ));
        }
        if let Some(error) = error {
            // The evaluation and its local cache pins have unwound. Release the
            // partial reads too before reclaiming or retrying with a fresh row.
            drop(reads);
            if is_dependency_memory_error(&error)
                && env.reclaim_or_wait_neigh_cache(&mut cache_gen)?
            {
                continue;
            }
            return Err(error);
        }
        return Ok((verdict, reads, false));
    }
}

/// Admit both CSR arrays before changing any logical state, so a memory refusal can
/// retry this row after dropping the rest of its batch.
fn admit_discovery_row(
    env: &Env<'_>,
    t: &mut Typing,
    graph: &mut Dependencies,
    i: usize,
    (r, reads, always_false): &mut DiscoveryResult<'_>,
    pair_limit: usize,
) -> anyhow::Result<()> {
    env.limits.check()?;
    reads.values.sort_unstable();
    reads.values.dedup();
    let start = *graph.starts.values.last().unwrap();
    let end = edge_offset(start, reads.values.len(), graph.edge_limit)?;
    graph
        .edges
        .reserve(end as usize, |bytes| env.reserve_dependencies(bytes))?;
    graph
        .starts
        .reserve(i + 2, |bytes| env.reserve_dependencies(bytes))?;
    for (j, &pair) in reads.values.iter().enumerate() {
        if j.is_multiple_of(CHECK_EVERY) {
            env.limits.check()?;
        }
        graph.edges.values.push(t.intern(pair, pair_limit)?);
    }
    graph.starts.values.push(end);
    t.always_false.push(*always_false);
    let state = match r {
        Tri::True => TRUE,
        Tri::False => FALSE,
        Tri::Unknown => ALIVE,
    };
    t.state[i].store(state, Ordering::Relaxed);
    Ok(())
}

/// Breadth-first discovery with bounded batches within each logical wave.
fn discover(
    env: &Env<'_>,
    t: &mut Typing,
    graph: &mut Dependencies,
    fixed: Option<&Fixed<'_>>,
    pair_limit: usize,
) -> anyhow::Result<()> {
    let pending = PendingReads {
        used: AtomicU64::new(0),
        limit: env.pending_read_bytes,
    };
    let mut lo = 0usize;
    while lo < t.pairs.len() {
        let hi = t.pairs.len();
        let wave = lo..hi;
        let mut batch_limit = DISCOVERY_BATCH;
        let mut first = lo;
        'batch: while first < hi {
            env.limits.check()?;
            env.output.budget().check()?;
            let last = first.saturating_add(batch_limit).min(hi);
            let count = last - first;
            if count == 1 {
                let mut worker = Worker::new(&env.registry, env.snap);
                let admission = DiscoveryReads::Single {
                    start: *graph.starts.values.last().unwrap(),
                    limit: graph.edge_limit,
                    pair_limit,
                };
                let mut row = discover_row(env, t, first, &wave, fixed, admission, &mut worker)?;
                t.evaluations += 1;
                admit_discovery_row(env, t, graph, first, &mut row, pair_limit)?;
                first = last;
                continue;
            }
            let batch = || {
                let mut scratch = allocation_bytes::<u32>(count)?
                    + allocation_bytes::<DiscoveryResult<'_>>(count)?;
                if env.parallel && count >= PARALLEL_MIN {
                    // Chunk results can coexist with the flattened batch.
                    scratch += allocation_bytes::<DiscoveryResult<'_>>(count)?
                        + allocation_bytes::<anyhow::Result<Vec<DiscoveryResult<'_>>>>(
                            count.div_ceil(CHUNK),
                        )?;
                }
                let storage = env.reserve_dependencies(scratch)?;
                let frontier: Vec<u32> = (first as u32..last as u32).collect();
                let rows = env.par_map(&env.registry, &frontier, |worker, i| {
                    let admission = DiscoveryReads::Batch(&pending);
                    discover_row(env, t, i as usize, &wave, fixed, admission, worker)
                })?;
                Ok::<_, anyhow::Error>((storage, rows))
            };
            let (storage, rows) = match batch() {
                Ok(batch) => batch,
                Err(error)
                    if error.is::<PendingReadLimit>() || is_dependency_memory_error(&error) =>
                {
                    batch_limit = count.div_ceil(2);
                    continue;
                }
                Err(error) => return Err(error),
            };
            t.evaluations += count as u64;
            let mut rows = rows.into_iter();
            while let Some(mut row) = rows.next() {
                let capacity = graph.edges.values.capacity();
                if let Err(error) = admit_discovery_row(env, t, graph, first, &mut row, pair_limit)
                {
                    if !is_dependency_memory_error(&error) {
                        return Err(error);
                    }
                    batch_limit = (last - first).div_ceil(2);
                    if graph.edges.values.capacity() != capacity {
                        // Edge growth succeeded but offset growth failed. Rebuilding
                        // the reads alongside the larger edge array may no longer
                        // fit. Keep this row and release the rest before retrying.
                        drop(rows);
                        drop(storage);
                        env.output.budget().check()?;
                        admit_discovery_row(env, t, graph, first, &mut row, pair_limit)?;
                        first += 1;
                    }
                    continue 'batch;
                }
                first += 1;
            }
        }
        lo = hi;
    }
    Ok(())
}

/// Per stratum, the greatest fixed point in waves.
fn refine(
    env: &Env<'_>,
    t: &mut Typing,
    graph: Dependencies,
    fixed: Option<&Fixed<'_>>,
) -> anyhow::Result<()> {
    let n = t.pairs.len();
    // Hold the forward CSR's admission while building its reverse.
    let starts = &graph.starts.values;
    let edges = &graph.edges.values;
    // The reverse CSR has exactly one entry per deduplicated forward edge.
    // Check its final offset before reserving either reverse array, even if
    // the first row alone would fit. A stop takes precedence over refusal.
    env.limits.check()?;
    edge_offset(0, edges.len(), graph.edge_limit)?;
    let rows = starts.len();
    let row_bytes = allocation_bytes::<u32>(rows)?;
    let _reverse = env.reserve_dependencies(row_bytes + allocation_bytes::<u32>(edges.len())?)?;
    let mut rstarts = vec![0u32; rows];
    for (i, &j) in edges.iter().enumerate() {
        if i.is_multiple_of(CHECK_EVERY) {
            env.limits.check()?;
        }
        let count = &mut rstarts[j as usize + 1];
        *count = edge_offset(*count, 1, graph.edge_limit)?;
    }
    for i in 0..n {
        if i.is_multiple_of(CHECK_EVERY) {
            env.limits.check()?;
        }
        rstarts[i + 1] = edge_offset(rstarts[i], rstarts[i + 1] as usize, graph.edge_limit)?;
    }
    let mut redges = vec![0u32; edges.len()];
    {
        let _fill = env.reserve_dependencies(row_bytes)?;
        let mut fill = rstarts.clone();
        for i in 0..n {
            if i.is_multiple_of(CHECK_EVERY) {
                env.limits.check()?;
            }
            let start = starts[i] as usize;
            let end = starts[i + 1] as usize;
            for (offset, &j) in edges[start..end].iter().enumerate() {
                if (start + offset).is_multiple_of(CHECK_EVERY) {
                    env.limits.check()?;
                }
                let cursor = &mut fill[j as usize];
                redges[*cursor as usize] = i as u32;
                // A cursor reaches at most its row end, checked in the prefix sum.
                *cursor += 1;
            }
        }
    }
    drop(graph);
    let stratum = |i: usize| env.ir.pairs[t.pairs[i].1.index()].stratum;
    let last = env.ir.strata.max(1) - 1;
    let mut by_stratum: Vec<Vec<u32>> = vec![Vec::new(); last as usize + 1];
    for i in 0..n {
        if i.is_multiple_of(CHECK_EVERY) {
            env.limits.check()?;
        }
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
                let start = rstarts[f] as usize;
                let end = rstarts[f + 1] as usize;
                for (offset, &q) in redges[start..end].iter().enumerate() {
                    if offset.is_multiple_of(CHECK_EVERY) {
                        env.limits.check()?;
                    }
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
    fn i15_edge_offsets_bound_dense_typing_independently_of_pairs() {
        let snap = make_store(
            "ex:a ex:p ex:a, ex:b, ex:c ; ex:q ex:a, ex:b, ex:c .
             ex:b ex:p ex:a, ex:b, ex:c ; ex:q ex:a, ex:b, ex:c .
             ex:c ex:p ex:a, ex:b, ex:c ; ex:q ex:a, ex:b, ex:c .",
        );
        let schema = make_schema(
            "ex:S { ex:p @ex:S + ; ex:q @ex:S + }
             ex:Pruned @ex:S AND [ex:other]",
        );
        let data = DataGraph::new(snap.clone(), None, &[], &[]).unwrap();
        let opts = ValidateOptions {
            parallel: false,
            max_pairs: Some(3),
            ..Default::default()
        };
        let root = crate::shapemap::output_root(&snap, &opts, None).unwrap();
        let mut env = Env::new(
            schema.ir(),
            &snap,
            &data,
            schema.prefixes(),
            Vec::new(),
            &opts,
            &root,
        );
        let kind = schema.label(&format!("{EX}S")).unwrap();
        let seeds = ["a", "b", "c"].map(|n| (iri_id(&snap, n), kind));

        let exact = run_fixed_with_edge_limit(&env, &seeds, None, 9).unwrap();
        assert_eq!(
            exact.values().collect::<Vec<_>>(),
            run(&env, &seeds).unwrap().values().collect::<Vec<_>>()
        );
        assert_eq!(exact.len(), 3);
        assert!(exact.values().all(|(_, v)| v == Verdict::True));

        let err = run_fixed_with_edge_limit(&env, &seeds, None, 8)
            .err()
            .unwrap();
        assert!(matches!(
            err.downcast_ref::<sparkles_core::Error>(),
            Some(sparkles_core::Error::BudgetExceeded(b))
                if b.kind == BudgetKind::ValidationWork && b.limit == 8 && b.requested == 9
        ));

        let kind = schema.label(&format!("{EX}Pruned")).unwrap();
        let pruned = run_fixed_with_edge_limit(&env, &[(seeds[0].0, kind)], None, 0).unwrap();
        assert_eq!(pruned.len(), 1);
        assert_eq!(pruned.values().next().unwrap().1, Verdict::AlwaysFalse);

        env.max_pairs = Some(2);
        let err = run_fixed_with_edge_limit(&env, &seeds, None, 9)
            .err()
            .unwrap();
        assert!(matches!(
            err.downcast_ref::<sparkles_core::Error>(),
            Some(sparkles_core::Error::BudgetExceeded(b))
                if b.kind == BudgetKind::ValidationWork && b.limit == 2 && b.requested == 3
        ));
    }

    #[test]
    fn i15_typing_buffer_admits_growth_before_allocation() {
        let snap = make_store("");
        let limit = 64 * 1024;
        let opts = ValidateOptions {
            selector_query: Some(QueryOptions {
                max_memory_bytes: Some(limit),
                ..Default::default()
            }),
            ..Default::default()
        };
        let root = crate::shapemap::output_root(&snap, &opts, None).unwrap();
        let budget = root.budget();
        let mut buf = AdmittedVec::default();
        buf.push(1u32, |bytes| budget.reserve(bytes)).unwrap();
        let original = buf.values.capacity();

        let mut low = 0;
        let mut high = limit;
        while low < high {
            let mid = low + (high - low).div_ceil(2);
            if budget.reserve(mid).is_ok() {
                low = mid;
            } else {
                high = mid - 1;
            }
        }
        let hold = budget.reserve(low).unwrap();
        assert!(matches!(
            buf.reserve(original + 1, |bytes| budget.reserve(bytes)),
            Err(sparkles_core::Error::BudgetExceeded(b)) if b.kind == BudgetKind::Memory
        ));
        assert_eq!(buf.values.capacity(), original);
        assert_eq!(buf.values, [1]);
        drop(hold);
        buf.reserve(original + 1, |bytes| budget.reserve(bytes))
            .unwrap();
        assert!(buf.values.capacity() > original);
    }

    #[test]
    fn i15_native_edge_offset_refuses_wrap() {
        assert_eq!(edge_offset(u32::MAX - 1, 1, u32::MAX).unwrap(), u32::MAX);
        assert!(matches!(
            edge_offset(u32::MAX, 1, u32::MAX),
            Err(sparkles_core::Error::BudgetExceeded(b))
                if b.kind == BudgetKind::ValidationWork
                    && b.limit == u64::from(u32::MAX)
                    && b.requested == u64::from(u32::MAX) + 1
        ));
    }

    #[test]
    fn i15_r2_pending_dependency_batches_preserve_wave_visibility() {
        use std::fmt::Write as _;

        let mut ttl = String::from("ex:reader ex:p ex:middle .\nex:middle ex:p ex:n0 .\n");
        for i in 0..DISCOVERY_BATCH {
            writeln!(ttl, "ex:n{i} ex:p ex:other .").unwrap();
        }
        let snap = make_store(&ttl);
        let schema = make_schema(
            "ex:Leaf [ex:other] ex:Middle { ex:p @ex:Leaf } ex:Reader { ex:p @ex:Middle }",
        );
        let data = DataGraph::new(snap.clone(), None, &[], &[]).unwrap();
        let opts = ValidateOptions::default();
        let root = crate::shapemap::output_root(&snap, &opts, None).unwrap();
        let mut env = Env::new(
            schema.ir(),
            &snap,
            &data,
            schema.prefixes(),
            Vec::new(),
            &opts,
            &root,
        );
        let leaf = schema.label(&format!("{EX}Leaf")).unwrap();
        let middle = schema.label(&format!("{EX}Middle")).unwrap();
        let reader = schema.label(&format!("{EX}Reader")).unwrap();
        let middle_pair = (iri_id(&snap, "middle"), middle);
        let reader_pair = (iri_id(&snap, "reader"), reader);
        let mut seeds = (0..DISCOVERY_BATCH)
            .map(|i| (iri_id(&snap, &format!("n{i}")), leaf))
            .collect::<Vec<_>>();
        // Middle reads the leaf after the physical batch that decided it.
        seeds.extend([middle_pair, reader_pair]);

        for parallel in [false, true] {
            env.parallel = parallel;
            for (seeds, limit) in [(&seeds[..=DISCOVERY_BATCH], 0), (seeds.as_slice(), 1)] {
                let err = run_fixed_with_edge_limit(&env, seeds, None, limit)
                    .err()
                    .expect("each same-wave read must consume an edge");
                assert!(matches!(
                    err.downcast_ref::<sparkles_core::Error>(),
                    Some(sparkles_core::Error::BudgetExceeded(b))
                        if b.kind == BudgetKind::ValidationWork
                            && b.limit == u64::from(limit)
                            && b.requested == u64::from(limit) + 1
                ));
            }
            let exact = run_fixed_with_edge_limit(&env, &seeds, None, 2).unwrap();
            assert_eq!(exact.len(), seeds.len());
            assert!(exact.values().all(|(_, verdict)| !verdict.holds()));
            assert_eq!(
                exact.values().nth(DISCOVERY_BATCH),
                Some((middle_pair, Verdict::False))
            );
            // Reader initially sees Middle alive. Its edge must schedule it again.
            assert_eq!(exact.values().last(), Some((reader_pair, Verdict::False)));
            assert_eq!(exact.waves, [2]);
            assert_eq!(exact.evaluations, seeds.len() as u64 + 3);
        }
    }

    #[test]
    fn i15_r2_pending_dependency_scratch_rebatches_and_releases() {
        use std::fmt::Write as _;

        let mut ttl = String::new();
        for i in 0..PARALLEL_MIN {
            writeln!(ttl, "ex:n{i} ex:p ex:other .").unwrap();
        }
        let snap = make_store(&ttl);
        let schema = make_schema(
            "ex:Target [ex:other] ex:Copy @ex:Target AND @ex:Target
             ex:Pruned @ex:Target AND [ex:other]
             ex:Other [ex:another]
             ex:Repeated @ex:Target AND @ex:Other AND @ex:Target AND @ex:Other AND @ex:Target",
        );
        let data = DataGraph::new(snap.clone(), None, &[], &[]).unwrap();
        let opts = ValidateOptions::default();
        let root = crate::shapemap::output_root(&snap, &opts, None).unwrap();
        let mut env = Env::new(
            schema.ir(),
            &snap,
            &data,
            schema.prefixes(),
            Vec::new(),
            &opts,
            &root,
        );
        let copy = schema.label(&format!("{EX}Copy")).unwrap();
        let seeds = (0..PARALLEL_MIN)
            .map(|i| (iri_id(&snap, &format!("n{i}")), copy))
            .collect::<Vec<_>>();
        let reads = AtomicU64::new(0);
        let fixed = |_, _| {
            reads.fetch_add(1, Ordering::Relaxed);
            None
        };
        let reference = run_fixed(&env, &seeds, Some(&fixed)).unwrap();
        assert_eq!(reference.len(), 2 * seeds.len());
        let reference_reads = reads.swap(0, Ordering::Relaxed);
        assert!(reference_reads >= seeds.len() as u64);
        env.pending_read_bytes = allocation_bytes::<(Id, PairKind)>(32).unwrap();
        for parallel in [false, true] {
            env.parallel = parallel;
            let typing =
                run_fixed_with_edge_limit(&env, &seeds, Some(&fixed), PARALLEL_MIN as u32).unwrap();
            assert!(typing.values().eq(reference.values()));
            // Rejected batches call the reader but do not add to the evaluation count.
            assert_eq!(typing.evaluations, reference.evaluations);
            assert!(
                reads.swap(0, Ordering::Relaxed) > reference_reads,
                "the pending allowance must force a retry"
            );
        }

        env.pending_read_bytes = allocation_bytes::<(Id, PairKind)>(4).unwrap();
        let repeated = schema.label(&format!("{EX}Repeated")).unwrap();
        let typing = run_fixed_with_edge_limit(&env, &[(seeds[0].0, repeated)], None, 2).unwrap();
        assert_eq!(typing.len(), 3);

        env.pending_read_bytes = 0;
        assert_eq!(run(&env, &seeds[..1]).unwrap().len(), 2);
        let prune = schema.label(&format!("{EX}Pruned")).unwrap();
        let typing = run_fixed_with_edge_limit(&env, &[(seeds[0].0, prune)], None, 0).unwrap();
        assert_eq!(
            typing.values().collect::<Vec<_>>(),
            vec![((seeds[0].0, prune), Verdict::AlwaysFalse)]
        );
    }

    #[test]
    fn i15_r3_wide_row_runs_alone_under_unlimited_memory() {
        let snap = make_store("ex:root ex:p ex:a, ex:b, ex:c, ex:d, ex:e, ex:f .");
        let schema = make_schema("ex:S { ex:p @ex:T + } ex:T IRI ex:Pruned @ex:S AND [ex:other]");
        let data = DataGraph::new(snap.clone(), None, &[], &[]).unwrap();
        let subject = iri_id(&snap, "root");
        let kind = schema.label(&format!("{EX}S")).unwrap();
        let target = schema.label(&format!("{EX}T")).unwrap();
        let seeds = [(subject, target), (subject, kind)];

        for selector_query in [None, Some(QueryOptions::default())] {
            let opts = ValidateOptions {
                selector_query,
                ..Default::default()
            };
            let root = crate::shapemap::output_root(&snap, &opts, None).unwrap();
            let mut env = Env::new(
                schema.ir(),
                &snap,
                &data,
                schema.prefixes(),
                Vec::new(),
                &opts,
                &root,
            );
            let expected = run(&env, &seeds).unwrap().values().collect::<Vec<_>>();
            env.pending_read_bytes = allocation_bytes::<(Id, PairKind)>(4).unwrap();
            let actual = run_fixed_with_edge_limit(&env, &seeds, None, 6).unwrap();
            assert_eq!(actual.values().collect::<Vec<_>>(), expected);
            assert_eq!(actual.len(), 8);
            assert!(actual.values().all(|(_, verdict)| verdict.holds()));

            let error = run_fixed_with_edge_limit(&env, &seeds, None, 5)
                .err()
                .unwrap();
            assert!(matches!(
                error.downcast_ref::<sparkles_core::Error>(),
                Some(sparkles_core::Error::BudgetExceeded(b))
                    if b.kind == BudgetKind::ValidationWork && b.limit == 5 && b.requested == 6
            ));
            let prune = schema.label(&format!("{EX}Pruned")).unwrap();
            let pruned = run_fixed_with_edge_limit(&env, &[(subject, prune)], None, 0).unwrap();
            assert_eq!(
                pruned.values().collect::<Vec<_>>(),
                vec![((subject, prune), Verdict::AlwaysFalse)]
            );
        }
    }

    #[test]
    fn i15_r3_real_account_retries_metadata_reads_and_partial_csr() {
        let snap = make_store("ex:root ex:p ex:a, ex:b, ex:c, ex:d .");
        let schema = make_schema("ex:S { ex:p @ex:T + } ex:T IRI");
        let data = DataGraph::new(snap.clone(), None, &[], &[]).unwrap();
        let limit = 128 * 1024;
        let opts = ValidateOptions {
            selector_query: Some(QueryOptions {
                max_memory_bytes: Some(limit),
                ..Default::default()
            }),
            ..Default::default()
        };
        let root = crate::shapemap::output_root(&snap, &opts, None).unwrap();
        let budget = root.budget();
        let mut env = Env::new(
            schema.ir(),
            &snap,
            &data,
            schema.prefixes(),
            Vec::new(),
            &opts,
            &root,
        )
        .with_neigh_cache_bytes(0);
        let subject = iri_id(&snap, "root");
        let kind = schema.label(&format!("{EX}S")).unwrap();
        let target = schema.label(&format!("{EX}T")).unwrap();
        let seeds = [(subject, target), (subject, kind)];
        let reference = run(&env, &seeds).unwrap();
        let expected = reference.values().collect::<Vec<_>>();
        assert_eq!(expected.len(), seeds.len() + 4);
        assert!(expected.iter().all(|(_, verdict)| verdict.holds()));

        let mut low = 0;
        let mut high = limit;
        while low < high {
            let mid = low + (high - low).div_ceil(2);
            if budget.reserve(mid).is_ok() {
                low = mid;
            } else {
                high = mid - 1;
            }
        }
        let starts = allocation_bytes::<u32>(4).unwrap();
        let batch = allocation_bytes::<u32>(2).unwrap()
            + allocation_bytes::<DiscoveryResult<'_>>(2).unwrap();
        let reads = allocation_bytes::<(Id, PairKind)>(4).unwrap();
        let slots = starts + batch;
        for parallel in [false, true] {
            env.parallel = parallel;
            for credit in [slots - 1, slots + reads - 1, slots + reads] {
                let hold = budget.reserve(low - credit).unwrap();
                let result = run_fixed_with_edge_limit(&env, &seeds, None, 4).unwrap();
                assert_eq!(result.values().collect::<Vec<_>>(), expected);
                if credit == slots + reads {
                    // The first row commits before reserving the second row's edges.
                    assert!(result.evaluations > reference.evaluations);
                }
                assert!(budget.reserve(credit).is_ok());
                drop(hold);
            }
        }

        let hold = budget.reserve(low - starts).unwrap();
        let error = run(&env, &seeds[1..]).err().unwrap();
        assert!(matches!(
            error.downcast_ref::<sparkles_core::Error>(),
            Some(sparkles_core::Error::BudgetExceeded(b))
                if b.kind == BudgetKind::Memory && b.limit == limit
        ));
        assert!(budget.reserve(starts).is_ok());
        drop(hold);
        assert!(budget.reserve(low).is_ok());
    }

    #[cfg(target_pointer_width = "64")]
    #[test]
    fn i15_r6_offset_retry_keeps_wide_row_and_releases_credit() {
        use std::fmt::Write as _;

        let mut ttl = String::new();
        for i in 0..384 {
            writeln!(ttl, "ex:a ex:p ex:n{i} .").unwrap();
            if i < 33 {
                writeln!(ttl, "ex:b ex:p ex:n{i} .").unwrap();
            }
        }
        let snap = make_store(&ttl);
        let schema = make_schema("ex:S { ex:p @ex:T + } ex:T IRI");
        let data = DataGraph::new(snap.clone(), None, &[], &[]).unwrap();
        let limit = 128 * 1024;
        let opts = ValidateOptions {
            parallel: false,
            selector_query: Some(QueryOptions {
                max_memory_bytes: Some(limit),
                ..Default::default()
            }),
            ..Default::default()
        };
        let root = crate::shapemap::output_root(&snap, &opts, None).unwrap();
        let budget = root.budget();
        let mut env = Env::new(
            schema.ir(),
            &snap,
            &data,
            schema.prefixes(),
            Vec::new(),
            &opts,
            &root,
        )
        .with_neigh_cache_bytes(0);
        let target = schema.label(&format!("{EX}T")).unwrap();
        let source = schema.label(&format!("{EX}S")).unwrap();
        let mut seeds = (0..255)
            .map(|i| (iri_id(&snap, &format!("n{i}")), target))
            .collect::<Vec<_>>();
        seeds.extend(["a", "b"].map(|n| (iri_id(&snap, n), source)));
        let reference = run(&env, &seeds).unwrap();
        assert_eq!(reference.len(), 386);
        assert!(reference.values().all(|(_, v)| v.holds()));

        let (mut low, mut high) = (0, limit);
        while low < high {
            let mid = low + (high - low).div_ceil(2);
            if budget.reserve(mid).is_ok() {
                low = mid;
            } else {
                high = mid - 1;
            }
        }
        // Row 255 grows both arrays. The two-row batch can grow the edges,
        // but the old and new offsets only fit after releasing its sibling.
        let credit = 13_600;
        let hold = budget.reserve(low - credit).unwrap();
        for allowance in [0, env.pending_read_bytes] {
            env.pending_read_bytes = allowance;
            let actual = run_fixed_with_edge_limit(&env, &seeds, None, 417).unwrap();
            assert!(actual.values().eq(reference.values()));
            if allowance != 0 {
                assert!(actual.evaluations > reference.evaluations);
            }
            assert!(budget.reserve(credit).is_ok());
        }
        let error = run_fixed_with_edge_limit(&env, &seeds, None, 416)
            .err()
            .unwrap();
        assert!(matches!(
            error.downcast_ref::<sparkles_core::Error>(),
            Some(sparkles_core::Error::BudgetExceeded(b))
                if b.kind == BudgetKind::ValidationWork && b.limit == 416 && b.requested == 417
        ));
        assert!(budget.reserve(credit).is_ok());
        drop(hold);
        assert!(budget.reserve(low).is_ok());
    }

    #[test]
    fn i15_r6_singleton_stops_at_pair_limit_and_defers_work_errors() {
        use std::fmt::Write as _;

        let mut ttl = String::new();
        for i in 0..65 {
            writeln!(ttl, "ex:a ex:p ex:n{i} .").unwrap();
        }
        let snap = make_store(&ttl);
        let schema = make_schema(
            "ex:S { ex:p @ex:T + } ex:T IRI
             ex:Pruned { ex:p @ex:T + } AND [ex:other]
             ex:Pass { ex:p @ex:T + } OR IRI",
        );
        let data = DataGraph::new(snap.clone(), None, &[], &[]).unwrap();
        let seed = |label| {
            [(
                iri_id(&snap, "a"),
                schema.label(&format!("{EX}{label}")).unwrap(),
            )]
        };
        for selector_query in [None, Some(QueryOptions::default())] {
            let opts = ValidateOptions {
                selector_query,
                ..Default::default()
            };
            let root = crate::shapemap::output_root(&snap, &opts, None).unwrap();
            let mut env = Env::new(
                schema.ir(),
                &snap,
                &data,
                schema.prefixes(),
                Vec::new(),
                &opts,
                &root,
            );
            SINGLE_READ_PEAK.set(0);
            assert_eq!(run(&env, &seed("S")).unwrap().len(), 66);
            assert!(SINGLE_READ_PEAK.replace(0) >= allocation_bytes::<(Id, PairKind)>(65).unwrap());

            env.max_pairs = Some(1);
            let error = run(&env, &seed("S")).err().unwrap();
            assert!(matches!(
                error.downcast_ref::<sparkles_core::Error>(),
                Some(sparkles_core::Error::BudgetExceeded(b))
                    if b.kind == BudgetKind::ValidationWork && b.limit == 1 && b.requested == 2
            ));
            assert_eq!(SINGLE_READ_PEAK.replace(0), 0);
            for (label, verdict) in [("Pruned", Verdict::AlwaysFalse), ("Pass", Verdict::True)] {
                let seeds = seed(label);
                let actual = run(&env, &seeds).unwrap();
                assert!(actual.values().eq([(seeds[0], verdict)]));
                assert_eq!(SINGLE_READ_PEAK.replace(0), 0);
            }

            let fixed = run_fixed(&env, &seed("S"), Some(&|_, _| Some(true))).unwrap();
            assert!(fixed.values().eq([(seed("S")[0], Verdict::True)]));
            assert_eq!(SINGLE_READ_PEAK.replace(0), 0);

            let cancel = Arc::new(AtomicBool::new(false));
            env.limits.cancel = Some(cancel.clone());
            let calls = AtomicU64::new(0);
            let fixed = |_, _| {
                if calls.fetch_add(1, Ordering::Relaxed) == 1 {
                    cancel.store(true, Ordering::Relaxed);
                }
                None
            };
            let error = run_fixed(&env, &seed("Pass"), Some(&fixed)).err().unwrap();
            assert!(cancel.load(Ordering::Relaxed));
            assert!(matches!(
                error.downcast_ref::<sparkles_core::Error>(),
                Some(sparkles_core::Error::Cancelled)
            ));
        }
    }

    #[test]
    fn i15_r6_singleton_counts_only_distinct_new_pairs() {
        let snap = make_store("ex:a ex:p ex:b .");
        let schema = make_schema(
            "ex:Reader @ex:T AND @ex:Known AND @ex:T AND @ex:U AND @ex:V AND @ex:Known
             ex:Known IRI ex:T IRI ex:U IRI ex:V IRI",
        );
        let data = DataGraph::new(snap.clone(), None, &[], &[]).unwrap();
        let opts = ValidateOptions {
            max_pairs: Some(5),
            ..Default::default()
        };
        let root = crate::shapemap::output_root(&snap, &opts, None).unwrap();
        let mut env = Env::new(
            schema.ir(),
            &snap,
            &data,
            schema.prefixes(),
            Vec::new(),
            &opts,
            &root,
        );
        env.pending_read_bytes = 0;
        let seeds = ["Reader", "Known"].map(|label| {
            (
                iri_id(&snap, "a"),
                schema.label(&format!("{EX}{label}")).unwrap(),
            )
        });
        let exact = run_fixed_with_edge_limit(&env, &seeds, None, 4).unwrap();
        assert_eq!(exact.len(), 5);
        assert!(exact.values().all(|(_, v)| v.holds()));
        env.max_pairs = Some(4);
        let error = run_fixed_with_edge_limit(&env, &seeds, None, 4)
            .err()
            .unwrap();
        assert!(matches!(
            error.downcast_ref::<sparkles_core::Error>(),
            Some(sparkles_core::Error::BudgetExceeded(b))
                if b.kind == BudgetKind::ValidationWork && b.limit == 4 && b.requested == 5
        ));
    }

    #[test]
    fn i15_r3_real_account_shrinks_parallel_batch() {
        use std::fmt::Write as _;

        let mut ttl = String::new();
        for i in 0..PARALLEL_MIN {
            writeln!(ttl, "ex:n{i} ex:p ex:other .").unwrap();
        }
        let snap = make_store(&ttl);
        let schema = make_schema("ex:Target IRI ex:Copy @ex:Target AND IRI");
        let data = DataGraph::new(snap.clone(), None, &[], &[]).unwrap();
        let limit = 256 * 1024;
        let opts = ValidateOptions {
            pool: Some(Arc::new(
                rayon::ThreadPoolBuilder::new()
                    .num_threads(2)
                    .build()
                    .unwrap(),
            )),
            selector_query: Some(QueryOptions {
                max_memory_bytes: Some(limit),
                ..Default::default()
            }),
            ..Default::default()
        };
        let root = crate::shapemap::output_root(&snap, &opts, None).unwrap();
        let budget = root.budget();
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
        let copy = schema.label(&format!("{EX}Copy")).unwrap();
        let seeds = (0..PARALLEL_MIN)
            .map(|i| (iri_id(&snap, &format!("n{i}")), copy))
            .collect::<Vec<_>>();
        let reads = AtomicU64::new(0);
        let fixed = |_, _| {
            reads.fetch_add(1, Ordering::Relaxed);
            None
        };
        let reference = run_fixed(&env, &seeds, Some(&fixed)).unwrap();
        assert_eq!(reference.len(), 2 * seeds.len());
        assert_eq!(reads.swap(0, Ordering::Relaxed), seeds.len() as u64);

        let mut low = 0;
        let mut high = limit;
        while low < high {
            let mid = low + (high - low).div_ceil(2);
            if budget.reserve(mid).is_ok() {
                low = mid;
            } else {
                high = mid - 1;
            }
        }
        // The parallel batch's wrapper fits, with too little credit for even one
        // complete worker chunk. The same graph and a smaller batch fit together.
        let scratch = allocation_bytes::<u32>(PARALLEL_MIN).unwrap()
            + 2 * allocation_bytes::<DiscoveryResult<'_>>(PARALLEL_MIN).unwrap()
            + allocation_bytes::<anyhow::Result<Vec<DiscoveryResult<'_>>>>(
                PARALLEL_MIN.div_ceil(CHUNK),
            )
            .unwrap();
        let credit = scratch + 1024;
        let hold = budget.reserve(low - credit).unwrap();
        let actual =
            run_fixed_with_edge_limit(&env, &seeds, Some(&fixed), PARALLEL_MIN as u32).unwrap();
        assert!(actual.values().all(|(_, verdict)| verdict.holds()));
        assert!(actual.values().eq(reference.values()));
        assert_eq!(actual.evaluations, reference.evaluations);
        assert!(
            reads.load(Ordering::Relaxed) > seeds.len() as u64,
            "parallel workers must retry after a read admission failure"
        );
        assert!(budget.reserve(credit).is_ok());
        drop(hold);
    }

    #[test]
    fn reverse_offset_refusal_precedes_allocation_and_preserves_stop_kind() {
        let snap = make_store("ex:a ex:p ex:a ; ex:q ex:a .");
        let schema = make_schema("ex:S { ex:p @ex:S ; ex:q @ex:S }");
        let data = DataGraph::new(snap.clone(), None, &[], &[]).unwrap();
        let opts = ValidateOptions {
            selector_query: Some(QueryOptions {
                max_memory_bytes: Some(128 * 1024),
                ..Default::default()
            }),
            ..Default::default()
        };
        let root = crate::shapemap::output_root(&snap, &opts, None).unwrap();
        let mut env = Env::new(
            schema.ir(),
            &snap,
            &data,
            schema.prefixes(),
            Vec::new(),
            &opts,
            &root,
        );
        let seeds = [(iri_id(&snap, "a"), schema.label(&format!("{EX}S")).unwrap())];
        // Both predicates depend on the same pair. One edge fits exactly.
        let mut typing = run_fixed_with_edge_limit(&env, &seeds, None, 1).unwrap();
        assert_eq!(typing.values().next().unwrap().1, Verdict::True);
        let graph = |edge_limit| Dependencies {
            starts: AdmittedVec {
                values: vec![0, 1],
                ..Default::default()
            },
            edges: AdmittedVec {
                values: vec![0],
                ..Default::default()
            },
            edge_limit,
        };
        // Exercise reverse admission independently, with no credit for even
        // the offsets. A valid offset must still report the memory refusal.
        env.neigh_cache.clear();
        let mut held = Vec::new();
        for step in [1024, 1] {
            while let Ok(r) = root.budget().reserve(step) {
                held.push(r);
            }
        }
        for (limit, kind) in [(0, BudgetKind::ValidationWork), (1, BudgetKind::Memory)] {
            let error = refine(&env, &mut typing, graph(limit), None).unwrap_err();
            assert!(
                matches!(error.downcast_ref::<sparkles_core::Error>(),
                Some(sparkles_core::Error::BudgetExceeded(b)) if b.kind == kind),
                "{error}"
            );
        }
        env.limits.cancel = Some(Arc::new(AtomicBool::new(true)));
        let error = refine(&env, &mut typing, graph(0), None).unwrap_err();
        assert!(matches!(
            error.downcast_ref::<sparkles_core::Error>(),
            Some(sparkles_core::Error::Cancelled)
        ));
    }

    #[test]
    fn i15_r2_reverse_csr_reclaims_optional_cache_before_refusal() {
        let snap = make_store("");
        let schema = make_schema("ex:S { ex:p . }");
        let data = DataGraph::new(snap.clone(), None, &[], &[]).unwrap();
        let limit = 128 * 1024;
        let opts = ValidateOptions {
            selector_query: Some(QueryOptions {
                max_memory_bytes: Some(limit),
                ..Default::default()
            }),
            ..Default::default()
        };
        let root = crate::shapemap::output_root(&snap, &opts, None).unwrap();
        let budget = root.budget();
        let env = Env::new(
            schema.ir(),
            &snap,
            &data,
            schema.prefixes(),
            Vec::new(),
            &opts,
            &root,
        );
        let mut graph = Dependencies {
            starts: AdmittedVec::default(),
            edges: AdmittedVec::default(),
            edge_limit: u32::MAX,
        };
        graph
            .starts
            .push(0, |bytes| env.reserve_dependencies(bytes))
            .unwrap();
        env.neigh_cache
            .insert(
                (Id::UNDEF, ShapeId(0)),
                FetchOutcome::FailFast,
                &Neigh::default(),
                budget,
            )
            .unwrap();
        assert!(env.neigh_cache.get((Id::UNDEF, ShapeId(0))).is_some());

        let available = || {
            let (mut low, mut high) = (0, limit);
            while low < high {
                let mid = low + (high - low).div_ceil(2);
                if budget.reserve(mid).is_ok() {
                    low = mid;
                } else {
                    high = mid - 1;
                }
            }
            low
        };
        let block = budget.reserve(available()).unwrap();
        assert!(budget.reserve(4).is_err());
        let mut typing = Typing {
            index: FxHashMap::default(),
            pairs: Vec::new(),
            state: Vec::new(),
            always_false: Vec::new(),
            waves: Vec::new(),
            evaluations: 0,
        };
        refine(&env, &mut typing, graph, None).unwrap();
        assert_eq!(env.neigh_cache.live_bytes(), 0);
        drop(block);
        let block = budget.reserve(available()).unwrap();
        assert!(matches!(
            env.reserve_dependencies(4),
            Err(sparkles_core::Error::BudgetExceeded(b)) if b.kind == BudgetKind::Memory
        ));
        drop(block);
        assert!(env.reserve_dependencies(4).is_ok());
    }

    #[test]
    fn i15_r2_pending_read_reclaims_optional_cache_and_retries_cleanly() {
        let snap = make_store("ex:n ex:p ex:a, ex:b, ex:c, ex:d, ex:e .");
        let schema = make_schema("ex:Target IRI ex:Reader { ex:p @ex:Target + }");
        let data = DataGraph::new(snap.clone(), None, &[], &[]).unwrap();
        let limit = 128 * 1024;
        let opts = ValidateOptions {
            selector_query: Some(QueryOptions {
                max_memory_bytes: Some(limit),
                ..Default::default()
            }),
            ..Default::default()
        };
        let root = crate::shapemap::output_root(&snap, &opts, None).unwrap();
        let budget = root.budget();
        let env = Env::new(
            schema.ir(),
            &snap,
            &data,
            schema.prefixes(),
            Vec::new(),
            &opts,
            &root,
        );
        let node = iri_id(&snap, "n");
        let target = schema.label(&format!("{EX}Target")).unwrap();
        let mut dependencies = ["a", "b", "c", "d", "e"].map(|n| (iri_id(&snap, n), target));
        dependencies.sort_unstable();
        let reader = schema.label(&format!("{EX}Reader")).unwrap();
        let se = env.ir.pairs[reader.index()].se;
        let Se::Shape(shape) = env.ir.ses[se.index()] else {
            panic!("the reader must own a neighbourhood");
        };
        let available = || {
            let (mut low, mut high) = (0, limit);
            while low < high {
                let mid = low + (high - low).div_ceil(2);
                if budget.reserve(mid).is_ok() {
                    low = mid;
                } else {
                    high = mid - 1;
                }
            }
            low
        };
        let baseline = available();
        let mut worker = Worker::new(&env.registry, &snap);
        assert_eq!(
            env.eval(se, node, &|_, _| Tri::Unknown, &mut worker)
                .unwrap(),
            Tri::Unknown
        );
        assert!(env.neigh_cache.get((node, shape)).is_some());
        let (hits, _) = env.neigh_cache.stats();

        let initial_bytes = allocation_bytes::<(Id, PairKind)>(4).unwrap();
        let grown_bytes = allocation_bytes::<(Id, PairKind)>(8).unwrap();
        let hold = budget.reserve(available() - initial_bytes).unwrap();
        // The read can fill its first buffer while pinned. Growing it needs cache credit.
        assert!(budget.reserve(initial_bytes).is_ok());
        assert!(matches!(
            budget.reserve(grown_bytes),
            Err(sparkles_core::Error::BudgetExceeded(b)) if b.kind == BudgetKind::Memory
        ));
        let mut typing = Typing {
            index: FxHashMap::default(),
            pairs: Vec::new(),
            state: Vec::new(),
            always_false: Vec::new(),
            waves: Vec::new(),
            evaluations: 0,
        };
        typing.intern((node, reader), 1).unwrap();
        let pending = PendingReads {
            used: AtomicU64::new(0),
            limit: 1024,
        };
        let (verdict, mut reads, always_false) = discover_row(
            &env,
            &typing,
            0,
            &(0..1),
            None,
            DiscoveryReads::Batch(&pending),
            &mut worker,
        )
        .unwrap();
        assert_eq!(verdict, Tri::Unknown);
        assert!(!always_false);
        reads.values.sort_unstable();
        assert_eq!(reads.values, dependencies);
        assert_eq!(pending.used.load(Ordering::Relaxed), grown_bytes);
        assert_eq!(env.neigh_cache.stats().0, hits + 1);
        assert_eq!(env.neigh_cache.live_bytes(), 0);
        // The retained buffer is the only remaining charge beyond the pressure hold.
        let recovered = baseline - hold.bytes();
        assert_eq!(available(), recovered - grown_bytes);
        drop(reads);
        assert_eq!(pending.used.load(Ordering::Relaxed), 0);
        assert_eq!(available(), recovered);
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
        // Reserve near the remaining budget after `SnapshotOutputRoot`'s ~9.6 KiB setup:
        // fits when cleared (releasing entries, containers, and fixed shard table),
        // exceeds `limit` when repopulated.
        let probe_bytes = limit - 10 * 1024 - 512;
        assert!(probe_bytes + live + 9 * 1024 > limit);
        // Part A: clearing the cache releases its entries, containers, and fixed shard table.
        assert!(env_charged.neigh_cache.clear());
        assert_eq!(env_charged.neigh_cache.fixed_bytes(), 0);
        assert_eq!(env_charged.neigh_cache.live_bytes(), 0);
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
        assert_eq!(env_charged.neigh_cache.fixed_bytes(), fixed);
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
        let cache = NeighCache::new(64 * 1024);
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
        let cache = NeighCache::new(cap);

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
        let cache = NeighCache::new(cap);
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
        assert_eq!(env.neigh_cache.fixed_bytes(), 0);
        assert_eq!(env.neigh_cache.live_bytes(), 0);
    }

    #[test]
    fn parallel_pinned_reader_and_fail_fast_refusal_do_not_fail_mandatory_work() {
        // Round 2 P2 #3 + Round 3 P2 #1 & P3 #5:
        // (A) Tight-boundary finite-budget parallel test with a 16-shard cache holding a
        //     pinned reader while another worker needs memory credit for mandatory matcher
        //     work: clearing entries alone is insufficient without also dropping the fixed
        //     shard table reservation, pinned reader credit stays charged until its `Arc`
        //     drops, a racing worker that observed the pre-clear generation still retries,
        //     and the thread rendezvous is panic-safe via channels.
        // (B) Force memory refusal specifically on a `FailFast` cache entry and verify
        //     evaluation returns `Ok(Tri::False)` with zero retained fixed cache bytes.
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
        ttl.push_str("ex:extra0");
        for j in 1..=200 {
            if j == 1 {
                ttl.push_str(&format!(" ex:r {j}"));
            } else {
                ttl.push_str(&format!(" , {j}"));
            }
        }
        ttl.push_str(" .\n");
        ttl.push_str("ex:extra1 ex:r 1 , 2 , 3 .\n");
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
             ex:Small {{ ex:r xsd:integer {{1,250}} }}\n\
             ex:Short {{ ex:s xsd:integer {{1,1}} }}"
        ));
        let data = DataGraph::new(snap.clone(), None, &[], &[]).unwrap();
        // 512 KiB budget -> 64 KiB cache sub-budget -> 16 shards (~2.6+ KiB fixed table).
        // Use a generous 5 s safety timeout so a regression fails cleanly instead of hanging,
        // while still asserting that matching succeeds before `release_tx` fires.
        let limit = 512 * 1024;
        let opts = ValidateOptions {
            parallel: true,
            timeout: Some(Duration::from_secs(5)),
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
        // Unused empty cache holds zero bytes before first insert.
        assert_eq!(env.neigh_cache.fixed_bytes(), 0);
        assert_eq!(env.neigh_cache.live_bytes(), 0);

        let small_kind = schema.label(&format!("{EX}Small")).unwrap();
        let Se::Shape(small_sid) =
            schema.ir().ses[schema.ir().pairs[small_kind.index()].se.index()]
        else {
            panic!("expected shape");
        };
        let target_kind = schema.label(&format!("{EX}Target")).unwrap();
        let short_kind = schema.label(&format!("{EX}Short")).unwrap();

        // Populate cache with `ex:pinned` (~180 B) and `ex:extra0` (~1.1 KiB + containers).
        let read = |_: Id, _: PairKind| Tri::True;
        let mut w = Worker::new(&env.registry, &snap);
        for local in ["pinned", "extra0"] {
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
        let fixed_before = env.neigh_cache.fixed_bytes();
        let unpinned_and_containers =
            env.neigh_cache.live_payload_bytes() + env.neigh_cache.container_bytes();
        assert!(fixed_before >= 2000, "expected 16-shard fixed table");
        // Unpinned entries + containers alone (< 2.8 KiB) are smaller than `ex:Target`'s
        // ClassStore + FlowNet (~4.0 KiB), so mandatory matching succeeds ONLY because
        // `reclaim_since` also drops the fixed shard table reservation while keeping the
        // pinned reader live.
        assert!(unpinned_and_containers < 2800);
        assert!(unpinned_and_containers + fixed_before > 4200);

        // Drain spare budget down to < 64 B so mandatory `ex:Target` MUST reclaim BOTH
        // unpinned entries AND the fixed shard table to fit alongside the pinned reader.
        let mut held = Vec::new();
        let mut step = 256 * 1024u64;
        while step >= 64 {
            while let Ok(r) = root.budget().reserve(step) {
                held.push(r);
            }
            step /= 2;
        }

        let gen_before_clear = env.neigh_cache_reclaim_gen();
        let pinned_key = (iri_id(&snap, "pinned"), small_sid);
        let (pinned_tx, pinned_rx) = std::sync::mpsc::channel::<bool>();
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();

        let env_ref = &env;
        let snap_ref = &snap;
        let small_se = schema.ir().pairs[small_kind.index()].se;
        let extra1_id = iri_id(&snap, "extra1");
        let read_ref = &read;

        let (
            peer_had_reader,
            peer_racing_entries,
            verdict,
            disabled,
            table_array_after,
            counter_after,
            pinned_live,
        ) = std::thread::scope(|scope| {
            let handle = scope.spawn(move || {
                let reader = env_ref.neigh_cache.get(pinned_key);
                let had_reader = reader.is_some();
                let _ = pinned_tx.send(had_reader);
                drop(pinned_tx);
                // Wait until main releases us (or unwinds and drops `release_tx`).
                let _ = release_rx.recv();
                // Racing worker trying to re-fill after pressure disable must be a no-op.
                let mut racing_w = Worker::new(&env_ref.registry, snap_ref);
                let _ = env_ref.eval(small_se, extra1_id, read_ref, &mut racing_w);
                let racing_entries = env_ref.neigh_cache.entry_count();
                drop(reader);
                (had_reader, racing_entries)
            });

            let peer_ok = pinned_rx.recv().unwrap_or(false);
            let mut match_w = Worker::new(&env.registry, &snap);
            let verdict = env.eval(
                schema.ir().pairs[target_kind.index()].se,
                iri_id(&snap, "target"),
                &read,
                &mut match_w,
            );
            let disabled = env.neigh_cache.is_disabled();
            let table_array_after = env.neigh_cache.table_array_bytes();
            let counter_after = env.neigh_cache.live_counter_bytes();
            let pinned_live = env.neigh_cache.live_payload_bytes();
            // Always release peer before asserting so test failures never hang.
            let _ = release_tx.send(());
            drop(release_tx);
            let (had_reader, racing_entries) = handle.join().expect("reader thread panicked");
            assert!(peer_ok, "reader thread failed to acquire pinned entry");
            (
                had_reader,
                racing_entries,
                verdict,
                disabled,
                table_array_after,
                counter_after,
                pinned_live,
            )
        });

        assert!(peer_had_reader);
        assert_eq!(verdict.unwrap(), Tri::True);
        assert!(disabled);
        assert_eq!(
            table_array_after, 0,
            "fixed shard array reservation must drop on disable"
        );
        assert_eq!(
            counter_after,
            shard_counter_bytes().unwrap(),
            "pinned reader's per-shard Arc counter must stay charged until Arc drops"
        );
        assert!(
            pinned_live > 0,
            "pinned reader credit must remain charged until Arc drops"
        );
        assert_eq!(peer_racing_entries, 0);
        // After the pinned reader dropped, counter, payload, and total cache bytes reach 0.
        assert_eq!(env.neigh_cache.live_counter_bytes(), 0);
        assert_eq!(env.neigh_cache.live_payload_bytes(), 0);
        assert_eq!(env.neigh_cache.live_bytes(), 0);
        // A concurrent worker that observed `gen_before_clear` before another thread
        // drained the cache still gets `true` from `reclaim_since`, while a fresh
        // generation observes no new reclamation.
        assert!(env.neigh_cache.reclaim_since(gen_before_clear));
        let gen_settled = env.neigh_cache_reclaim_gen();
        assert!(!env.neigh_cache.reclaim_since(gen_settled));
        drop(held);

        // Part A2: ultra-tight boundary where ONLY releasing an in-flight pinned reader
        // makes mandatory `ex:Target` fit; mandatory worker waits via `ReaderDrain`, wakes
        // when the reader drops, retries, and succeeds.
        let root_drain = crate::shapemap::output_root(&snap, &opts, None).unwrap();
        let env_drain = Env::new(
            schema.ir(),
            &snap,
            &data,
            schema.prefixes(),
            Vec::new(),
            &opts,
            &root_drain,
        );
        let mut w_drain = Worker::new(&env_drain.registry, &snap);
        // Populate ONLY `ex:extra0` (large ~1.7 KiB payload) and pin it.
        assert_eq!(
            env_drain
                .eval(small_se, iri_id(&snap, "extra0"), &read, &mut w_drain)
                .unwrap(),
            Tri::True
        );
        let pinned_big_key = (iri_id(&snap, "extra0"), small_sid);
        let reader_big = env_drain
            .neigh_cache
            .get(pinned_big_key)
            .expect("big entry cached");
        // Drop the shard table so ONLY `reader_big` (~1.7 KiB) remains charged on cache.
        assert!(env_drain.neigh_cache.reclaim_since(0));
        let pinned_big_bytes = env_drain.neigh_cache.live_bytes();
        assert!(pinned_big_bytes >= 1500);
        // Reserve spare budget so ~3.2 KiB remain free while `reader_big` is pinned
        // (< ClassStore + FlowNet ~4.0 KiB), and ~4.9 KiB once `reader_big` drops!
        let free_with_pinned = {
            let mut lo = 0u64;
            let mut hi = limit;
            while lo < hi {
                let mid = lo + (hi - lo).div_ceil(2);
                if let Ok(r) = root_drain.budget().reserve(mid) {
                    drop(r);
                    lo = mid;
                } else {
                    hi = mid - 1;
                }
            }
            lo
        };
        let tight_hold = root_drain
            .budget()
            .reserve(free_with_pinned - 3000)
            .unwrap();
        // Synchronize deterministically on waiter registration so the main thread is
        // guaranteed to fail its first reservation and enter `wait_for_reader_release`
        // BEFORE `reader_big` drops.
        let env_drain_ref = &env_drain;
        let drain_verdict = std::thread::scope(|scope| {
            let handle = scope.spawn(move || {
                let start = Instant::now();
                while env_drain_ref.neigh_cache.wait_entries() == 0 {
                    assert!(
                        start.elapsed() < Duration::from_secs(5),
                        "timed out waiting for main thread to register in wait_for_reader_release"
                    );
                    std::thread::sleep(Duration::from_millis(1));
                }
                drop(reader_big);
            });
            let mut match_w = Worker::new(&env_drain.registry, &snap);
            let res = env_drain.eval(
                schema.ir().pairs[target_kind.index()].se,
                iri_id(&snap, "target"),
                &read,
                &mut match_w,
            );
            handle.join().expect("drain peer panicked");
            res
        });
        assert!(
            env_drain.neigh_cache.wait_entries() > 0,
            "expected wait_for_reader_release path to be exercised"
        );
        assert_eq!(
            drain_verdict.unwrap(),
            Tri::True,
            "mandatory evaluation should wait for in-flight pinned reader release and succeed"
        );
        assert_eq!(env_drain.neigh_cache.live_bytes(), 0);
        drop(tight_hold);

        // Part A3: cancellation tripped while registered in `wait_for_reader_release`
        // returns Cancelled promptly instead of hanging.
        let cancel_flag = Arc::new(AtomicBool::new(false));
        let cancel_opts = ValidateOptions {
            parallel: true,
            cancel: Some(Arc::clone(&cancel_flag)),
            selector_query: Some(QueryOptions {
                max_memory_bytes: Some(limit),
                ..Default::default()
            }),
            ..Default::default()
        };
        let root_cancel = crate::shapemap::output_root(&snap, &cancel_opts, None).unwrap();
        let env_cancel = Env::new(
            schema.ir(),
            &snap,
            &data,
            schema.prefixes(),
            Vec::new(),
            &cancel_opts,
            &root_cancel,
        );
        let mut w_cancel = Worker::new(&env_cancel.registry, &snap);
        assert_eq!(
            env_cancel
                .eval(small_se, iri_id(&snap, "extra0"), &read, &mut w_cancel)
                .unwrap(),
            Tri::True
        );
        let pinned_forever = env_cancel.neigh_cache.get(pinned_big_key).unwrap();
        assert!(env_cancel.neigh_cache.reclaim_since(0));
        let mut cancel_drain = Vec::new();
        let mut step = 256 * 1024u64;
        while step >= 64 {
            while let Ok(r) = root_cancel.budget().reserve(step) {
                cancel_drain.push(r);
            }
            step /= 2;
        }
        let cancel_ref = Arc::clone(&cancel_flag);
        let env_cancel_ref = &env_cancel;
        let cancel_res = std::thread::scope(|scope| {
            let handle = scope.spawn(move || {
                let start = Instant::now();
                while env_cancel_ref.neigh_cache.wait_entries() == 0 {
                    assert!(
                        start.elapsed() < Duration::from_secs(5),
                        "timed out waiting for main thread to enter cancel wait path"
                    );
                    std::thread::sleep(Duration::from_millis(1));
                }
                cancel_ref.store(true, Ordering::Relaxed);
            });
            let mut match_w = Worker::new(&env_cancel.registry, &snap);
            let res = env_cancel.eval(
                schema.ir().pairs[target_kind.index()].se,
                iri_id(&snap, "target"),
                &read,
                &mut match_w,
            );
            handle.join().expect("cancel peer panicked");
            res
        });
        assert!(env_cancel.neigh_cache.wait_entries() > 0);
        assert!(
            matches!(
                cancel_res
                    .as_ref()
                    .err()
                    .and_then(|e| e.downcast_ref::<sparkles_core::Error>()),
                Some(sparkles_core::Error::Cancelled)
            ),
            "expected Cancelled while waiting on pinned reader, got {cancel_res:?}"
        );
        drop(pinned_forever);
        drop(cancel_drain);

        // Part A4: mid-initialization `ensure_table` rollback publishes a reclamation
        // generation under the write guard so concurrent workers never miss released credit.
        let root_rb = crate::shapemap::output_root(&snap, &opts, None).unwrap();
        let cache_rb = NeighCache::new(64 * 1024); // 16 shards
        let partial_headroom =
            shard_array_bytes(NEIGH_CACHE_SHARDS).unwrap() + 3 * shard_counter_bytes().unwrap();
        let free_rb = {
            let mut lo = 0u64;
            let mut hi = limit;
            while lo < hi {
                let mid = lo + (hi - lo).div_ceil(2);
                if let Ok(r) = root_rb.budget().reserve(mid) {
                    drop(r);
                    lo = mid;
                } else {
                    hi = mid - 1;
                }
            }
            lo
        };
        let rb_blocker = root_rb
            .budget()
            .reserve(free_rb - partial_headroom)
            .unwrap();
        let gen_before_rb = cache_rb.reclaim_generation();
        cache_rb
            .insert(
                (Id(1), ShapeId(0)),
                FetchOutcome::FailFast,
                &Neigh::default(),
                root_rb.budget(),
            )
            .unwrap();
        assert!(
            cache_rb.reclaim_generation() > gen_before_rb,
            "mid-initialization ensure_table rollback must publish a reclamation generation"
        );
        assert_eq!(cache_rb.fixed_bytes(), 0);
        assert_eq!(cache_rb.live_counter_bytes(), 0);
        assert!(
            root_rb.budget().reserve(partial_headroom).is_ok(),
            "all rolled-back reservations must be released back to OutputBudget"
        );
        drop(rb_blocker);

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
        let mut fill = Vec::new();
        let mut step = 256 * 1024u64;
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
        assert_eq!(env_ff.neigh_cache.fixed_bytes(), 0);
        drop(fill);
    }

    #[test]
    fn raw_neigh_cache_partial_fifo_eviction_tracks_physical_map_capacity() {
        // Round 2 P2 #4 + Round 3 P2 #2 + Round 4 P3 #5:
        // (A) Under repeated partial-FIFO evictions, tombstones trigger conservative
        //     old+replacement peak admission even when `len < map.capacity()`.
        // (B) At `len == map.capacity() == 14` with `order.len() < order.capacity()` (so
        //     only `map` grows from 16 -> 32 buckets), clamp OutputBudget headroom into
        //     `(steady_delta + payload, peak_container_delta)` BEFORE any FIFO eviction
        //     alters state, proving steady-state growth + payload fits while simultaneous
        //     old + replacement peak admission refuses, and then succeeds once restored.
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
        let cache = NeighCache::new(cap);
        // Empty cache holds zero fixed reservation until first insert.
        assert_eq!(cache.fixed_bytes(), 0);
        assert_eq!(cache.live_bytes(), 0);

        let make_neigh = |id: u64| Neigh {
            node: Id(id),
            preds: vec![Id(1)],
            values: vec![vec![Id(10), Id(20), Id(30)]],
            closed_violation: None,
        };

        let mut saw_eviction = false;
        let mut saw_tombstone_peak_guard = false;
        for i in 0..120u64 {
            let pre = cache.shard0_metrics();
            if let Some((pre_len, pre_cap, _, pre_tombstones, _)) = pre
                && pre_len < pre_cap
                && pre_len.saturating_add(pre_tombstones) >= pre_cap
            {
                saw_tombstone_peak_guard = true;
            }
            let n = make_neigh(i);
            cache
                .insert((Id(i), ShapeId(0)), FetchOutcome::Ok, &n, root.budget())
                .unwrap();
            assert!(cache.fixed_bytes() > 0);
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
            let (len, map_cap, map_phys_cap, _tombstones, container_bytes) =
                cache.shard0_metrics().expect("shard table live");
            assert!(map_phys_cap >= map_cap);
            let min_table_bytes = map_table_bytes(map_phys_cap).unwrap();
            assert!(container_bytes >= min_table_bytes);
            assert!(len <= map_cap);
        }
        assert!(saw_eviction, "expected FIFO eviction under 4 KiB cap");
        assert!(
            saw_tombstone_peak_guard,
            "expected tombstone counter to trigger old+replacement peak admission when len < capacity"
        );
        assert!(cache.map_phys_cap_sum() > 0);
        assert!(cache.live_bytes() <= cap);
        assert!(cache.clear());
        assert_eq!(cache.fixed_bytes(), 0);
        assert_eq!(cache.live_bytes(), 0);

        // Part B: exact-byte simultaneous old + replacement peak admission check BEFORE
        // any FIFO eviction alters shard state.
        let root2 = crate::shapemap::output_root(&snap, &opts, None).unwrap();
        let cache2 = NeighCache::new(16 * 1024);
        let empty = Neigh::default();
        let mut next_id = 0u64;
        // Fill `FailFast` entries until `map.len() == map.capacity() == 14` (16 buckets
        // about to double to 32 buckets) while `order.len() (14) < order.capacity() (15)`.
        loop {
            cache2
                .insert(
                    (Id(next_id), ShapeId(0)),
                    FetchOutcome::FailFast,
                    &empty,
                    root2.budget(),
                )
                .unwrap();
            next_id += 1;
            let (len, map_cap, phys_cap, _, _) = cache2.shard0_metrics().unwrap();
            if len == map_cap && phys_cap >= 14 {
                break;
            }
            assert!(next_id < 64);
        }
        let (_, _, phys_before, _, container_before) = cache2.shard0_metrics().unwrap();
        let (order_len, order_cap, peak_projected) = {
            let guard = cache2.table.read();
            let shard = guard.as_ref().unwrap().shards[0].read();
            (
                shard.order.len(),
                shard.order.capacity(),
                projected_peak_container_bytes(&shard).unwrap(),
            )
        };
        assert!(
            order_len < order_cap,
            "expected order ring buffer not to grow at len={order_len} cap={order_cap}"
        );
        let old_map = map_table_bytes(phys_before).unwrap();
        let new_map = map_table_bytes(phys_before * 2).unwrap();
        let steady_delta = new_map - old_map;
        let payload_one = cached_neigh_payload_bytes(FetchOutcome::FailFast, &empty).unwrap();
        let steady_needed = steady_delta + payload_one;
        let peak_container_delta = peak_projected - container_before;
        assert_eq!(peak_container_delta, new_map);
        assert!(
            steady_needed + 64 < peak_container_delta,
            "expected clean gap between steady growth+payload ({steady_needed}) and peak container delta ({peak_container_delta})"
        );

        // Measure exact remaining free bytes on `root2.budget()` via binary search and
        // reserve a single blocker leaving `target_free` strictly inside
        // `(steady_needed, peak_container_delta)`.
        let free_now = {
            let mut lo = 0u64;
            let mut hi = limit;
            while lo < hi {
                let mid = lo + (hi - lo).div_ceil(2);
                if let Ok(r) = root2.budget().reserve(mid) {
                    drop(r);
                    lo = mid;
                } else {
                    hi = mid - 1;
                }
            }
            lo
        };
        let target_free = steady_needed + 64;
        assert!(target_free > steady_needed && target_free < peak_container_delta);
        let blocker = root2.budget().reserve(free_now - target_free).unwrap();

        // Pre-eviction proof: steady-state growth + payload WOULD fit, whereas peak
        // (old + replacement) container admission is refused before FIFO eviction runs.
        let steady_probe = root2.budget().reserve(steady_needed);
        assert!(
            steady_probe.is_ok(),
            "expected steady-state growth + payload ({steady_needed} B) to fit in {target_free} B"
        );
        drop(steady_probe);
        let peak_probe = root2.budget().reserve(peak_container_delta);
        assert!(
            matches!(
                peak_probe,
                Err(sparkles_core::Error::BudgetExceeded(b)) if b.kind == BudgetKind::Memory
            ),
            "expected simultaneous old + replacement peak ({peak_container_delta} B) to be refused in {target_free} B"
        );

        // Now run `insert` under the blocker: map must NOT grow un-admitted.
        cache2
            .insert(
                (Id(next_id), ShapeId(0)),
                FetchOutcome::FailFast,
                &empty,
                root2.budget(),
            )
            .unwrap();
        let (_, _, phys_blocked, _, container_blocked) = cache2.shard0_metrics().unwrap();
        assert_eq!(
            phys_blocked, phys_before,
            "table must not grow when simultaneous old + replacement backing cannot be admitted"
        );
        assert!(container_blocked <= container_before);

        // Release the blocker: now simultaneous old + replacement peak fits, growth
        // succeeds once live entries exceed `phys_before`, and transient old-table credit
        // is released back to steady-state.
        drop(blocker);
        for k in 1..=(phys_before as u64 + 2) {
            cache2
                .insert(
                    (Id(next_id + k), ShapeId(0)),
                    FetchOutcome::FailFast,
                    &empty,
                    root2.budget(),
                )
                .unwrap();
        }
        let (_, _, phys_after, _, container_after) = cache2.shard0_metrics().unwrap();
        assert!(
            phys_after > phys_before,
            "expected map growth after headroom restored"
        );
        assert_eq!(
            container_after,
            map_table_bytes(phys_after).unwrap()
                + order_buf_bytes(
                    cache2.table.read().as_ref().unwrap().shards[0]
                        .read()
                        .order
                        .capacity()
                )
                .unwrap()
        );
    }

    #[test]
    fn mutated_each_of_to_one_of_overlapping_predicates_never_uses_stale_flow_eligibility() {
        // Round 3 P2 #3 + Round 4 P2 #2: mutating a compiled overlapping-predicate `EachOf`
        // (`ShapeClass != Flat`, so it routes through `general()` and the flow check) to
        // `OneOf` must produce the exact `OneOf` verdict across ALL entry points:
        // (1) `CompiledSchema::from_ir`, (2) raw `Env::new(&ir, ...)`, and
        // (3) raw `matcher::matches(&ir.shapes[0], ...)`.
        let schema = make_schema(
            "ex:S { ex:p xsd:integer MAXINCLUSIVE 5 {1,1} ; ex:p xsd:integer MININCLUSIVE 3 {1,1} }",
        );
        assert_ne!(
            schema.ir().shapes[0].class,
            crate::ir::ShapeClass::Flat,
            "overlapping predicates must route through general()/flow rather than flat()"
        );
        assert!(crate::ir::is_flat_each_of_te(
            &schema.ir().shapes[0].te,
            schema.ir().shapes[0].root,
            schema.ir().shapes[0].tcs.len(),
        ));

        let mut ir = schema.ir().clone();
        let root_te = ir.shapes[0].root.expect("shape root");
        match &mut ir.shapes[0].te[root_te.index()] {
            crate::ir::Te::EachOf {
                kids,
                min,
                max,
                acts,
            } => {
                let one_of = crate::ir::Te::OneOf {
                    kids: std::mem::take(kids),
                    min: *min,
                    max: *max,
                    acts: std::mem::take(acts),
                };
                ir.shapes[0].te[root_te.index()] = one_of;
            }
            other => panic!("expected EachOf root, got {other:?}"),
        }

        let snap = make_store(
            "ex:oneArc ex:p 4 .\n\
             ex:twoArcs ex:p 1 , 6 .\n",
        );
        let data = DataGraph::new(snap.clone(), None, &[], &[]).unwrap();
        let opts = ValidateOptions::default();
        let root = crate::shapemap::output_root(&snap, &opts, None).unwrap();
        let read = |_: Id, _: PairKind| Tri::True;
        let s_kind = schema.label(&format!("{EX}S")).unwrap();
        let se = ir.pairs[s_kind.index()].se;

        // Sanity: original `EachOf` via `Env::from_compiled` uses precomputed eligibility,
        // rejects `ex:oneArc` (1 arc), and accepts `ex:twoArcs` (2 arcs).
        let env_orig = Env::from_compiled(&schema, &snap, &data, Vec::new(), &opts, &root);
        assert_eq!(env_orig.precomputed_flat_each_of(ShapeId(0)), Some(true));
        let mut w_orig = Worker::new(&env_orig.registry, &snap);
        assert_eq!(
            env_orig
                .eval(se, iri_id(&snap, "oneArc"), &read, &mut w_orig)
                .unwrap(),
            Tri::False
        );
        assert_eq!(
            env_orig
                .eval(se, iri_id(&snap, "twoArcs"), &read, &mut w_orig)
                .unwrap(),
            Tri::True
        );

        // (1) Raw `Env::new(&ir, ...)` directly on the mutated IR (no precomputed slice).
        let env_raw = Env::new(
            &ir,
            &snap,
            &data,
            schema.prefixes(),
            Vec::new(),
            &opts,
            &root,
        );
        assert_eq!(env_raw.precomputed_flat_each_of(ShapeId(0)), None);
        let mut w_raw = Worker::new(&env_raw.registry, &snap);
        assert_eq!(
            env_raw
                .eval(se, iri_id(&snap, "oneArc"), &read, &mut w_raw)
                .unwrap(),
            Tri::True,
            "raw Env::new must accept ex:oneArc under mutated OneOf"
        );
        assert_eq!(
            env_raw
                .eval(se, iri_id(&snap, "twoArcs"), &read, &mut w_raw)
                .unwrap(),
            Tri::False,
            "raw Env::new must reject ex:twoArcs under mutated OneOf"
        );

        // (2) Rebinding `env.ir = &ir` on an `Env::from_compiled(&schema, ...)` invalidates
        // the precomputed slice via pointer identity check and derives lazily from `&ir`.
        let mut env_rebound = Env::from_compiled(&schema, &snap, &data, Vec::new(), &opts, &root);
        assert_eq!(env_rebound.precomputed_flat_each_of(ShapeId(0)), Some(true));
        env_rebound.ir = &ir;
        assert_eq!(
            env_rebound.precomputed_flat_each_of(ShapeId(0)),
            None,
            "rebinding env.ir must invalidate CompiledSchema's precomputed slice"
        );
        let mut w_rebound = Worker::new(&env_rebound.registry, &snap);
        assert_eq!(
            env_rebound
                .eval(se, iri_id(&snap, "oneArc"), &read, &mut w_rebound)
                .unwrap(),
            Tri::True,
            "rebound env.ir must accept ex:oneArc under mutated OneOf"
        );
        assert_eq!(
            env_rebound
                .eval(se, iri_id(&snap, "twoArcs"), &read, &mut w_rebound)
                .unwrap(),
            Tri::False,
            "rebound env.ir must reject ex:twoArcs under mutated OneOf"
        );

        // (3) Raw `matcher::matches(&ir.shapes[0], ...)` directly on the mutated ShapeIr.
        let mut n_one = Neigh::default();
        assert_eq!(
            neigh::fetch(
                &data,
                &env_raw.plan,
                iri_id(&snap, "oneArc"),
                ShapeId(0),
                &mut n_one
            )
            .unwrap(),
            FetchOutcome::Ok
        );
        let mut n_two = Neigh::default();
        assert_eq!(
            neigh::fetch(
                &data,
                &env_raw.plan,
                iri_id(&snap, "twoArcs"),
                ShapeId(0),
                &mut n_two
            )
            .unwrap(),
            FetchOutcome::Ok
        );
        let err_cell = RefCell::new(None);
        let val_fn = |v: Id, tc: TcId| env_raw.value(&ir.shapes[0], tc, v, &read, &err_cell);
        let mut acts = ActCtx::new(&env_raw.registry, &snap);
        assert_eq!(
            matcher::matches(
                &ir.shapes[0],
                &n_one,
                &val_fn,
                &mut Budget::new(None),
                &mut acts
            )
            .unwrap(),
            Tri::True,
            "raw matcher::matches must accept ex:oneArc under mutated OneOf"
        );
        assert_eq!(
            matcher::matches(
                &ir.shapes[0],
                &n_two,
                &val_fn,
                &mut Budget::new(None),
                &mut acts
            )
            .unwrap(),
            Tri::False,
            "raw matcher::matches must reject ex:twoArcs under mutated OneOf"
        );

        // (4) `CompiledSchema::from_ir` -> `Env::from_compiled`.
        let mutated = crate::CompiledSchema::from_ir(
            ir,
            schema.prefixes().clone(),
            schema.base().map(str::to_string),
        );
        let env_compiled = Env::from_compiled(&mutated, &snap, &data, Vec::new(), &opts, &root);
        assert_eq!(
            env_compiled.precomputed_flat_each_of(ShapeId(0)),
            Some(false)
        );
        let mut w_compiled = Worker::new(&env_compiled.registry, &snap);
        assert_eq!(
            env_compiled
                .eval(se, iri_id(&snap, "oneArc"), &read, &mut w_compiled)
                .unwrap(),
            Tri::True,
            "CompiledSchema::from_ir must accept ex:oneArc under mutated OneOf"
        );
        assert_eq!(
            env_compiled
                .eval(se, iri_id(&snap, "twoArcs"), &read, &mut w_compiled)
                .unwrap(),
            Tri::False,
            "CompiledSchema::from_ir must reject ex:twoArcs under mutated OneOf"
        );
    }

    #[test]
    fn single_thread_reentrant_read_term_does_not_self_deadlock_on_local_pin() {
        // Round 6 P2 #1: when a single-threaded `Read` callback calls `env.term()` while
        // `Env::shape` holds a borrowed cache pin on the SAME thread, `wait_for_reader_release`
        // must recognize `live <= local_pinned_bytes` and unwind immediately instead of
        // waiting forever on its own pin.
        let mut ttl = String::from("ex:node");
        for i in 1..=80 {
            if i == 1 {
                ttl.push_str(&format!(" ex:p ex:v{i}"));
            } else {
                ttl.push_str(&format!(" , ex:v{i}"));
            }
        }
        ttl.push_str(" .\nex:v1 ex:tag 1 .\n");
        let snap = make_store(&ttl);
        let schema = make_schema(
            "ex:S { ex:p @ex:Ref {1,100} }\n\
             ex:Ref { ex:tag xsd:integer {1,1} }",
        );
        let data = DataGraph::new(snap.clone(), None, &[], &[]).unwrap();
        let limit = 64 * 1024;
        let opts = ValidateOptions {
            parallel: false,
            timeout: Some(Duration::from_secs(5)),
            selector_query: Some(QueryOptions {
                max_memory_bytes: Some(limit),
                ..Default::default()
            }),
            ..Default::default()
        };
        let root = crate::shapemap::output_root(&snap, &opts, None).unwrap();
        let env = Env::from_compiled(&schema, &snap, &data, Vec::new(), &opts, &root);
        let s_kind = schema.label(&format!("{EX}S")).unwrap();
        let s_se = schema.ir().pairs[s_kind.index()].se;
        let node_id = iri_id(&snap, "node");

        // Warm the cache so the second evaluation borrows `ex:node` as a `LocalPinGuard`.
        let mut w = Worker::new(&env.registry, &snap);
        let allow_all = |_: Id, _: PairKind| Tri::True;
        assert_eq!(
            env.eval(s_se, node_id, &allow_all, &mut w).unwrap(),
            Tri::True
        );
        assert_eq!(env.neigh_cache.entry_count(), 1);

        // Drain spare budget to < 64 B so `env.term(v)` inside the reentrant `Read`
        // callback cannot fit even after the shard table drops (only this thread's own
        // `LocalPinGuard` remains live).
        let mut fill = Vec::new();
        let mut step = 32 * 1024u64;
        while step >= 32 {
            while let Ok(r) = root.budget().reserve(step) {
                fill.push(r);
            }
            step /= 2;
        }

        let kept_terms = RefCell::new(Vec::new());
        let saw_live_pin_on_err = RefCell::new(false);
        let term_err: RefCell<Option<sparkles_core::Error>> = RefCell::new(None);
        let reentrant_read = |v: Id, _: PairKind| {
            if term_err.borrow().is_none() {
                match env.term(v) {
                    Ok(t) => kept_terms.borrow_mut().push(t),
                    Err(e) => {
                        *saw_live_pin_on_err.borrow_mut() =
                            env.neigh_cache.live_payload_bytes() > 0;
                        *term_err.borrow_mut() = Some(e);
                    }
                }
            }
            Tri::True
        };
        let eval_res = env.eval(s_se, node_id, &reentrant_read, &mut w);
        assert_eq!(eval_res.unwrap(), Tri::True);
        assert!(
            *saw_live_pin_on_err.borrow(),
            "expected this thread's own cache pin to still be live when env.term() hit BudgetExceeded"
        );
        assert!(
            matches!(
                term_err.borrow().as_ref(),
                Some(sparkles_core::Error::BudgetExceeded(b)) if b.kind == BudgetKind::Memory
            ),
            "expected nested env.term() to fail immediately with Memory rather than deadlocking or timing out, got {:?}",
            term_err.borrow()
        );
        assert_eq!(
            env.neigh_cache.wait_entries(),
            0,
            "single-thread self-pin must never enter the peer wait loop"
        );
        assert_eq!(
            local_pin_depth(),
            0,
            "LocalPinGuard must clean up thread-local pin state on exit"
        );
        drop(kept_terms);
        drop(fill);
    }

    #[test]
    fn two_thread_reentrant_read_term_does_not_deadlock_on_mutual_pins() {
        // Round 7 P2 #1 + P3 #2: when two threads simultaneously hold distinct borrowed
        // cache pins on their stacks and both reentrantly call `env.term()` inside `Read`
        // under tight memory, seeing `local_pin_depth() > 0` must break the mutual wait
        // cycle immediately instead of waiting on each other until timeout.
        let mut ttl = String::new();
        for node in ["nodeA", "nodeB"] {
            ttl.push_str(&format!("ex:{node}"));
            for i in 1..=80 {
                if i == 1 {
                    ttl.push_str(&format!(" ex:p ex:v{i}"));
                } else {
                    ttl.push_str(&format!(" , ex:v{i}"));
                }
            }
            ttl.push_str(" .\n");
        }
        ttl.push_str("ex:v1 ex:tag 1 .\n");
        let snap = make_store(&ttl);
        let schema = make_schema(
            "ex:S { ex:p @ex:Ref {1,100} }\n\
             ex:Ref { ex:tag xsd:integer {1,1} }",
        );
        let data = DataGraph::new(snap.clone(), None, &[], &[]).unwrap();
        let limit = 64 * 1024;
        let opts = ValidateOptions {
            parallel: true,
            timeout: Some(Duration::from_secs(5)),
            selector_query: Some(QueryOptions {
                max_memory_bytes: Some(limit),
                ..Default::default()
            }),
            ..Default::default()
        };
        let root = crate::shapemap::output_root(&snap, &opts, None).unwrap();
        let env = Env::from_compiled(&schema, &snap, &data, Vec::new(), &opts, &root);
        let s_kind = schema.label(&format!("{EX}S")).unwrap();
        let s_se = schema.ir().pairs[s_kind.index()].se;
        let node_a = iri_id(&snap, "nodeA");
        let node_b = iri_id(&snap, "nodeB");

        // Warm cache with both `ex:nodeA` and `ex:nodeB` so both threads get cache hits.
        let mut w_warm = Worker::new(&env.registry, &snap);
        let allow_all = |_: Id, _: PairKind| Tri::True;
        assert_eq!(
            env.eval(s_se, node_a, &allow_all, &mut w_warm).unwrap(),
            Tri::True
        );
        assert_eq!(
            env.eval(s_se, node_b, &allow_all, &mut w_warm).unwrap(),
            Tri::True
        );
        assert_eq!(env.neigh_cache.entry_count(), 2);

        // Drain spare budget down to < 32 B so both threads exhaust any reclaimed table
        // headroom and hit `BudgetExceeded(Memory)` while both pins remain live.
        let mut fill = Vec::new();
        let mut step = 32 * 1024u64;
        while step >= 32 {
            while let Ok(r) = root.budget().reserve(step) {
                fill.push(r);
            }
            step /= 2;
        }

        // Panic-safe two-way rendezvous ensuring both threads hold distinct cache pins
        // before either calls `env.term()`.
        let (a_ready_tx, a_ready_rx) = std::sync::mpsc::channel::<()>();
        let (b_ready_tx, b_ready_rx) = std::sync::mpsc::channel::<()>();
        let env_ref = &env;
        let snap_ref = &snap;

        let run_peer = |node: Id,
                        ready_tx: std::sync::mpsc::Sender<()>,
                        peer_rx: std::sync::mpsc::Receiver<()>| {
            let synced = std::cell::Cell::new(false);
            let ready_tx = RefCell::new(Some(ready_tx));
            let kept = RefCell::new(Vec::new());
            let saw_live_pins = std::cell::Cell::new(false);
            let term_err: RefCell<Option<sparkles_core::Error>> = RefCell::new(None);
            let read = |v: Id, _: PairKind| {
                if !synced.replace(true) {
                    if let Some(tx) = ready_tx.borrow_mut().take() {
                        let _ = tx.send(());
                    }
                    let _ = peer_rx.recv();
                }
                if term_err.borrow().is_none() {
                    match env_ref.term(v) {
                        Ok(t) => kept.borrow_mut().push(t),
                        Err(e) => {
                            saw_live_pins.set(env_ref.neigh_cache.live_payload_bytes() > 0);
                            *term_err.borrow_mut() = Some(e);
                        }
                    }
                }
                Tri::True
            };
            let mut w = Worker::new(&env_ref.registry, snap_ref);
            let eval_res = env_ref.eval(s_se, node, &read, &mut w);
            let depth_after = local_pin_depth();
            drop(kept);
            (
                eval_res,
                term_err.into_inner(),
                saw_live_pins.get(),
                depth_after,
            )
        };

        let (res_a, res_b) = std::thread::scope(|scope| {
            let h_a = scope.spawn(move || run_peer(node_a, a_ready_tx, b_ready_rx));
            let res_b = run_peer(node_b, b_ready_tx, a_ready_rx);
            let res_a = h_a.join().expect("thread A panicked");
            (res_a, res_b)
        });

        for (label, (eval_res, err, saw_live, depth_after)) in [("A", res_a), ("B", res_b)] {
            assert_eq!(eval_res.unwrap(), Tri::True, "thread {label} eval failed");
            assert!(
                saw_live,
                "thread {label} expected peer/local pins still live on BudgetExceeded"
            );
            assert!(
                matches!(
                    err,
                    Some(sparkles_core::Error::BudgetExceeded(b)) if b.kind == BudgetKind::Memory
                ),
                "thread {label} expected immediate Memory error without timeout/deadlock, got {err:?}"
            );
            assert_eq!(depth_after, 0, "thread {label} leaked LocalPinGuard depth");
        }
        assert_eq!(
            env.neigh_cache.wait_entries(),
            0,
            "neither reentrant pinned thread may enter the peer wait loop"
        );
        assert_eq!(env.neigh_cache.live_bytes(), 0);
        drop(fill);
    }

    #[test]
    fn independent_env_b_waits_for_peer_release_while_env_a_pin_is_live() {
        // Round 8 P2: TLS pin tracking must be scoped to the current `NeighCache::id` so
        // holding a borrowed pin in independent Env A never suppresses a valid cooperative
        // reader-drain wait in independent Env B.
        let mut ttl = String::from("ex:target");
        for i in 1..=30 {
            if i == 1 {
                ttl.push_str(&format!(" ex:p {i}"));
            } else {
                ttl.push_str(&format!(" , {i}"));
            }
        }
        ttl.push_str(" .\nex:extra0");
        for j in 1..=200 {
            if j == 1 {
                ttl.push_str(&format!(" ex:r {j}"));
            } else {
                ttl.push_str(&format!(" , {j}"));
            }
        }
        ttl.push_str(" .\nex:nodeA ex:q ex:v1 , ex:v2 .\nex:v1 ex:tag 1 .\n");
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
             ex:Small {{ ex:r xsd:integer {{1,250}} }}\n\
             ex:OuterA {{ ex:q @ex:Ref {{1,10}} }}\n\
             ex:Ref {{ ex:tag xsd:integer {{1,1}} }}"
        ));
        let data = DataGraph::new(snap.clone(), None, &[], &[]).unwrap();
        let limit = 512 * 1024;
        let opts = ValidateOptions {
            parallel: true,
            timeout: Some(Duration::from_secs(5)),
            selector_query: Some(QueryOptions {
                max_memory_bytes: Some(limit),
                ..Default::default()
            }),
            ..Default::default()
        };

        // Independent SnapshotOutputRoot + Env for A and B.
        let root_a = crate::shapemap::output_root(&snap, &opts, None).unwrap();
        let env_a = Env::from_compiled(&schema, &snap, &data, Vec::new(), &opts, &root_a);
        let root_b = crate::shapemap::output_root(&snap, &opts, None).unwrap();
        let env_b = Env::from_compiled(&schema, &snap, &data, Vec::new(), &opts, &root_b);
        assert_ne!(env_a.neigh_cache.id(), env_b.neigh_cache.id());

        let outer_a_se =
            schema.ir().pairs[schema.label(&format!("{EX}OuterA")).unwrap().index()].se;
        let small_kind = schema.label(&format!("{EX}Small")).unwrap();
        let small_se = schema.ir().pairs[small_kind.index()].se;
        let Se::Shape(small_sid) = schema.ir().ses[small_se.index()] else {
            panic!("expected shape");
        };
        let target_se = schema.ir().pairs[schema.label(&format!("{EX}Target")).unwrap().index()].se;
        let allow_all = |_: Id, _: PairKind| Tri::True;

        // Warm A's cache so entering A borrows a `LocalPinGuard` for A's cache ID.
        let mut w_a = Worker::new(&env_a.registry, &snap);
        assert_eq!(
            env_a
                .eval(outer_a_se, iri_id(&snap, "nodeA"), &allow_all, &mut w_a)
                .unwrap(),
            Tri::True
        );
        assert_eq!(env_a.neigh_cache.entry_count(), 1);

        // Warm B's cache with `ex:extra0`, pin it, drop B's shard table, and clamp B's
        // OutputBudget so `ex:Target` ONLY fits once B's peer reader drops.
        let mut w_b_warm = Worker::new(&env_b.registry, &snap);
        assert_eq!(
            env_b
                .eval(small_se, iri_id(&snap, "extra0"), &allow_all, &mut w_b_warm)
                .unwrap(),
            Tri::True
        );
        let reader_b = env_b
            .neigh_cache
            .get((iri_id(&snap, "extra0"), small_sid))
            .expect("B entry cached");
        assert!(env_b.neigh_cache.reclaim_since(0));
        assert!(env_b.neigh_cache.live_bytes() >= 1500);

        let free_b = {
            let mut lo = 0u64;
            let mut hi = limit;
            while lo < hi {
                let mid = lo + (hi - lo).div_ceil(2);
                if let Ok(r) = root_b.budget().reserve(mid) {
                    drop(r);
                    lo = mid;
                } else {
                    hi = mid - 1;
                }
            }
            lo
        };
        let _hold_b = root_b.budget().reserve(free_b - 3000).unwrap();

        let env_b_ref = &env_b;
        let node_a_id = iri_id(&snap, "nodeA");
        let target_id = iri_id(&snap, "target");
        let b_outcome: RefCell<Option<anyhow::Result<Tri>>> = RefCell::new(None);
        let a_still_pinned_after_b = Cell::new(false);
        const NESTED_A_DEPTH: usize = 20;

        #[allow(clippy::too_many_arguments)]
        fn nested_eval_a(
            depth: usize,
            env_a: &Env<'_>,
            env_b: &Env<'_>,
            snap: &Arc<Snapshot>,
            outer_a_se: SeId,
            target_se: SeId,
            node_a: Id,
            target_id: Id,
            b_outcome: &RefCell<Option<anyhow::Result<Tri>>>,
            a_still_pinned_after_b: &Cell<bool>,
        ) -> anyhow::Result<Tri> {
            let mut w_a = Worker::new(&env_a.registry, snap);
            let read_a = |_: Id, _: PairKind| {
                if b_outcome.borrow().is_none() {
                    if depth < NESTED_A_DEPTH {
                        let r = nested_eval_a(
                            depth + 1,
                            env_a,
                            env_b,
                            snap,
                            outer_a_se,
                            target_se,
                            node_a,
                            target_id,
                            b_outcome,
                            a_still_pinned_after_b,
                        );
                        assert_eq!(r.unwrap(), Tri::True);
                    } else {
                        assert_eq!(local_pin_depth(), NESTED_A_DEPTH);
                        assert!(has_local_pin(env_a.neigh_cache.id()));
                        assert!(!has_local_pin(env_b.neigh_cache.id()));
                        assert!(env_a.neigh_cache.live_payload_bytes() > 0);
                        let mut w_b = Worker::new(&env_b.registry, snap);
                        let allow_all = |_: Id, _: PairKind| Tri::True;
                        let res = env_b.eval(target_se, target_id, &allow_all, &mut w_b);
                        a_still_pinned_after_b.set(
                            local_pin_depth() == NESTED_A_DEPTH
                                && has_local_pin(env_a.neigh_cache.id())
                                && env_a.neigh_cache.live_payload_bytes() > 0,
                        );
                        *b_outcome.borrow_mut() = Some(res);
                    }
                }
                Tri::True
            };
            env_a.eval(outer_a_se, node_a, &read_a, &mut w_a)
        }

        let env_a_eval = std::thread::scope(|scope| {
            let peer = scope.spawn(move || {
                let start = Instant::now();
                while env_b_ref.neigh_cache.wait_entries() == 0 {
                    assert!(
                        start.elapsed() < Duration::from_secs(5),
                        "timed out waiting for Env B to register cooperative wait while 20 Env A pins are live"
                    );
                    std::thread::sleep(Duration::from_millis(1));
                }
                drop(reader_b);
            });

            let eval_a = nested_eval_a(
                1,
                &env_a,
                &env_b,
                &snap,
                outer_a_se,
                target_se,
                node_a_id,
                target_id,
                &b_outcome,
                &a_still_pinned_after_b,
            );
            peer.join().expect("B peer thread panicked");
            eval_a
        });

        assert_eq!(env_a_eval.unwrap(), Tri::True);
        assert!(
            a_still_pinned_after_b.get(),
            "all 20 nested Env A pins must remain live while Env B waits and succeeds"
        );
        assert_eq!(
            b_outcome
                .into_inner()
                .expect("callback must run Env B")
                .unwrap(),
            Tri::True,
            "Env B must wait cooperatively for its peer and succeed even past 16 nested A pins"
        );
        assert!(env_b.neigh_cache.wait_entries() > 0);
        assert_eq!(env_b.neigh_cache.live_bytes(), 0);
        assert_eq!(local_pin_depth(), 0);
    }

    #[test]
    fn two_thread_cross_cache_reentrant_term_breaks_deadlock_without_timeout() {
        // Round 9 P2 #2: two threads hold warm cache pins on separate environments A and B
        // with independent OutputRoots and NO deadline/timeout. Synchronize their `Read`
        // callbacks so A's callback calls `B.term()` while B's calls `A.term()`. The
        // global wait-graph must detect the two-cache cycle immediately so one thread
        // breaks the cycle with `BudgetExceeded(Memory)`, releases its pin, and wakes the
        // other thread's `term()` to succeed without relying on any timeout.
        let mut ttl = String::new();
        for node in ["nodeA", "nodeB"] {
            ttl.push_str(&format!("ex:{node}"));
            for i in 1..=200 {
                if i == 1 {
                    ttl.push_str(&format!(" ex:p ex:v{i}"));
                } else {
                    ttl.push_str(&format!(" , ex:v{i}"));
                }
            }
            ttl.push_str(" .\n");
        }
        ttl.push_str("ex:v1 ex:tag 1 .\n");
        let snap = make_store(&ttl);
        let schema = make_schema(
            "ex:S { ex:p @ex:Ref {1,250} }\n\
             ex:Ref { ex:tag xsd:integer {1,1} }",
        );
        let data = DataGraph::new(snap.clone(), None, &[], &[]).unwrap();
        const BOUND: Duration = Duration::from_secs(5);
        let limit = 64 * 1024;
        // Explicitly NO timeout and NO deadline: completion must come purely from
        // wait-graph cycle detection, never from a timeout. `cancel` is a bounded test
        // safety latch that is tripped ONLY on regression failure to avoid hanging the
        // test harness, and must remain false on the passing path.
        let cancel = Arc::new(AtomicBool::new(false));
        let opts = ValidateOptions {
            parallel: true,
            timeout: None,
            deadline: None,
            cancel: Some(Arc::clone(&cancel)),
            selector_query: Some(QueryOptions {
                max_memory_bytes: Some(limit),
                ..Default::default()
            }),
            ..Default::default()
        };

        let root_a = crate::shapemap::output_root(&snap, &opts, None).unwrap();
        let env_a = Env::from_compiled(&schema, &snap, &data, Vec::new(), &opts, &root_a);
        let root_b = crate::shapemap::output_root(&snap, &opts, None).unwrap();
        let env_b = Env::from_compiled(&schema, &snap, &data, Vec::new(), &opts, &root_b);
        assert_ne!(env_a.neigh_cache.id(), env_b.neigh_cache.id());

        let s_se = schema.ir().pairs[schema.label(&format!("{EX}S")).unwrap().index()].se;
        let node_a = iri_id(&snap, "nodeA");
        let node_b = iri_id(&snap, "nodeB");
        let allow_all = |_: Id, _: PairKind| Tri::True;

        // Warm A with `ex:nodeA` (~1.7 KiB) and B with `ex:nodeB` (~1.7 KiB).
        let mut w_warm_a = Worker::new(&env_a.registry, &snap);
        assert_eq!(
            env_a.eval(s_se, node_a, &allow_all, &mut w_warm_a).unwrap(),
            Tri::True
        );
        assert_eq!(env_a.neigh_cache.entry_count(), 1);
        let mut w_warm_b = Worker::new(&env_b.registry, &snap);
        assert_eq!(
            env_b.eval(s_se, node_b, &allow_all, &mut w_warm_b).unwrap(),
            Tri::True
        );
        assert_eq!(env_b.neigh_cache.entry_count(), 1);

        // Two-stage bounded panic-safe rendezvous:
        // 1. Both threads take their warm cache hits and enter `Read` holding their pins.
        // 2. Coordinator drops both shard tables and drains both budgets to < 32 B so
        //    each cross-cache `term()` (~160 B) cannot fit until the peer drops its pin
        //    (~1.7 KiB), then releases both threads simultaneously.
        let (a_pinned_tx, a_pinned_rx) = std::sync::mpsc::channel::<()>();
        let (b_pinned_tx, b_pinned_rx) = std::sync::mpsc::channel::<()>();
        let (go_a_tx, go_a_rx) = std::sync::mpsc::channel::<()>();
        let (go_b_tx, go_b_rx) = std::sync::mpsc::channel::<()>();
        let (done_a_tx, done_a_rx) = std::sync::mpsc::channel::<()>();
        let (done_b_tx, done_b_rx) = std::sync::mpsc::channel::<()>();

        let env_a_ref = &env_a;
        let env_b_ref = &env_b;
        let snap_ref = &snap;

        let (res_a, res_b) = std::thread::scope(|scope| {
            let h_a = scope.spawn(move || {
                let ran = Cell::new(false);
                let tx = RefCell::new(Some(a_pinned_tx));
                let term_res: RefCell<Option<sparkles_core::Result<_>>> = RefCell::new(None);
                let read_a = |v: Id, _: PairKind| {
                    if !ran.replace(true) {
                        if let Some(t) = tx.borrow_mut().take() {
                            let _ = t.send(());
                        }
                        if go_a_rx.recv_timeout(BOUND).is_ok() {
                            *term_res.borrow_mut() = Some(env_b_ref.term(v));
                        }
                    }
                    Tri::True
                };
                let mut w = Worker::new(&env_a_ref.registry, snap_ref);
                let eval_res = env_a_ref.eval(s_se, node_a, &read_a, &mut w);
                let _ = done_a_tx.send(());
                (eval_res, term_res.into_inner(), local_pin_depth())
            });

            let h_b = scope.spawn(move || {
                let ran = Cell::new(false);
                let tx = RefCell::new(Some(b_pinned_tx));
                let term_res: RefCell<Option<sparkles_core::Result<_>>> = RefCell::new(None);
                let read_b = |v: Id, _: PairKind| {
                    if !ran.replace(true) {
                        if let Some(t) = tx.borrow_mut().take() {
                            let _ = t.send(());
                        }
                        if go_b_rx.recv_timeout(BOUND).is_ok() {
                            *term_res.borrow_mut() = Some(env_a_ref.term(v));
                        }
                    }
                    Tri::True
                };
                let mut w = Worker::new(&env_b_ref.registry, snap_ref);
                let eval_res = env_b_ref.eval(s_se, node_b, &read_b, &mut w);
                let _ = done_b_tx.send(());
                (eval_res, term_res.into_inner(), local_pin_depth())
            });

            if a_pinned_rx.recv_timeout(BOUND).is_err() || b_pinned_rx.recv_timeout(BOUND).is_err()
            {
                cancel.store(true, Ordering::Relaxed);
                drop(go_a_tx);
                drop(go_b_tx);
                let _ = h_a.join();
                let _ = h_b.join();
                panic!("workers failed to pin within {BOUND:?}");
            }
            // Drop both shard tables so ONLY each thread's pinned ~1.7 KiB payload remains
            // live on its cache, then drain spare headroom on both roots to < 32 B.
            assert!(env_a.neigh_cache.reclaim_since(0));
            assert!(env_b.neigh_cache.reclaim_since(0));
            assert!(env_a.neigh_cache.live_payload_bytes() >= 1500);
            assert!(env_b.neigh_cache.live_payload_bytes() >= 1500);
            let mut drain_a = Vec::new();
            let mut drain_b = Vec::new();
            let mut step = 32 * 1024u64;
            while step >= 32 {
                while let Ok(r) = root_a.budget().reserve(step) {
                    drain_a.push(r);
                }
                while let Ok(r) = root_b.budget().reserve(step) {
                    drain_b.push(r);
                }
                step /= 2;
            }
            let _ = go_a_tx.send(());
            let _ = go_b_tx.send(());
            drop(go_a_tx);
            drop(go_b_tx);

            let timed_out =
                done_a_rx.recv_timeout(BOUND).is_err() || done_b_rx.recv_timeout(BOUND).is_err();
            if timed_out {
                cancel.store(true, Ordering::Relaxed);
            }
            let res_a = h_a.join().expect("thread A panicked");
            let res_b = h_b.join().expect("thread B panicked");
            drop(drain_a);
            drop(drain_b);
            assert!(
                !timed_out,
                "two-thread cross-cache wait did not finish within {BOUND:?} (deadlock regression)"
            );
            (res_a, res_b)
        });

        assert!(
            !cancel.load(Ordering::Relaxed),
            "passing path must complete without triggering cancellation"
        );
        let (eval_a, term_a, depth_a) = res_a;
        let (eval_b, term_b, depth_b) = res_b;
        assert_eq!(eval_a.unwrap(), Tri::True);
        assert_eq!(eval_b.unwrap(), Tri::True);
        assert_eq!(depth_a, 0);
        assert_eq!(depth_b, 0);
        let term_a = term_a.expect("thread A must invoke B.term()");
        let term_b = term_b.expect("thread B must invoke A.term()");
        let ok_count = usize::from(term_a.is_ok()) + usize::from(term_b.is_ok());
        let mem_err_count = [&term_a, &term_b]
            .into_iter()
            .filter(|r| {
                matches!(
                    r,
                    Err(sparkles_core::Error::BudgetExceeded(b)) if b.kind == BudgetKind::Memory
                )
            })
            .count();
        // One thread breaks the two-cache cycle with `BudgetExceeded(Memory)`, unwinds,
        // and drops its pin; the other thread wakes, retries, and decodes cleanly.
        assert_eq!(
            (ok_count, mem_err_count),
            (1, 1),
            "expected one thread to break the cycle with Memory and the other to succeed: A={term_a:?}, B={term_b:?}"
        );
        assert_eq!(env_a.neigh_cache.live_bytes(), 0);
        assert_eq!(env_b.neigh_cache.live_bytes(), 0);
        assert!(
            !WAIT_GRAPH.lock().contains_cache(env_a.neigh_cache.id())
                && !WAIT_GRAPH.lock().contains_cache(env_b.neigh_cache.id()),
            "wait graph must unlink both Env A and Env B nodes on return"
        );
    }

    #[test]
    fn stale_satisfied_wait_node_does_not_falsely_refuse_second_waiter() {
        // Round 10 P2: Thread B (holding pin on B) waits on Cache A (`B -> A`). An
        // independent third reader (Thread C) drops its distinct pinned entry on Cache A,
        // advancing A's reclamation generation and satisfying B's wait. While B's
        // `WaitNode` is STILL linked in `WAIT_GRAPH` (paused at the post-wake hook before
        // unlink), Thread A (holding pin on A) calls `B.term()`. Cycle detection must
        // skip B's already-satisfied `WaitNode` instead of falsely refusing A, so A waits
        // on B, B finishes and releases B's pin, and BOTH decodes succeed.
        const BOUND: Duration = Duration::from_secs(5);
        let mut ttl = String::new();
        for node in ["nodeA", "nodeB", "nodeC"] {
            ttl.push_str(&format!("ex:{node}"));
            for i in 1..=200 {
                if i == 1 {
                    ttl.push_str(&format!(" ex:p ex:v{i}"));
                } else {
                    ttl.push_str(&format!(" , ex:v{i}"));
                }
            }
            ttl.push_str(" .\n");
        }
        ttl.push_str("ex:v1 ex:tag 1 .\n");
        let snap = make_store(&ttl);
        let schema = make_schema(
            "ex:S { ex:p @ex:Ref {1,250} }\n\
             ex:Ref { ex:tag xsd:integer {1,1} }",
        );
        let data = DataGraph::new(snap.clone(), None, &[], &[]).unwrap();
        let limit = 64 * 1024;
        let cancel = Arc::new(AtomicBool::new(false));
        let opts = ValidateOptions {
            parallel: true,
            timeout: None,
            deadline: None,
            cancel: Some(Arc::clone(&cancel)),
            selector_query: Some(QueryOptions {
                max_memory_bytes: Some(limit),
                ..Default::default()
            }),
            ..Default::default()
        };

        let root_a = crate::shapemap::output_root(&snap, &opts, None).unwrap();
        let env_a = Env::from_compiled(&schema, &snap, &data, Vec::new(), &opts, &root_a);
        let root_b = crate::shapemap::output_root(&snap, &opts, None).unwrap();
        let env_b = Env::from_compiled(&schema, &snap, &data, Vec::new(), &opts, &root_b);
        assert_ne!(env_a.neigh_cache.id(), env_b.neigh_cache.id());

        let s_se = schema.ir().pairs[schema.label(&format!("{EX}S")).unwrap().index()].se;
        let node_a = iri_id(&snap, "nodeA");
        let node_b = iri_id(&snap, "nodeB");
        let node_c = iri_id(&snap, "nodeC");
        let allow_all = |_: Id, _: PairKind| Tri::True;

        // Warm Cache A with two distinct entries (`nodeA` and `nodeC`, ~1.7 KiB each) and
        // Cache B with `nodeB` (~1.7 KiB).
        let mut w_warm_a = Worker::new(&env_a.registry, &snap);
        assert_eq!(
            env_a.eval(s_se, node_a, &allow_all, &mut w_warm_a).unwrap(),
            Tri::True
        );
        assert_eq!(
            env_a.eval(s_se, node_c, &allow_all, &mut w_warm_a).unwrap(),
            Tri::True
        );
        assert_eq!(env_a.neigh_cache.entry_count(), 2);
        let mut w_warm_b = Worker::new(&env_b.registry, &snap);
        assert_eq!(
            env_b.eval(s_se, node_b, &allow_all, &mut w_warm_b).unwrap(),
            Tri::True
        );
        assert_eq!(env_b.neigh_cache.entry_count(), 1);

        let (a_pinned_tx, a_pinned_rx) = std::sync::mpsc::channel::<()>();
        let (b_pinned_tx, b_pinned_rx) = std::sync::mpsc::channel::<()>();
        let (c_pinned_tx, c_pinned_rx) = std::sync::mpsc::channel::<()>();
        let (go_a_tx, go_a_rx) = std::sync::mpsc::channel::<()>();
        let (go_b_tx, go_b_rx) = std::sync::mpsc::channel::<()>();
        let (release_c_tx, release_c_rx) = std::sync::mpsc::channel::<()>();
        let (done_a_tx, done_a_rx) = std::sync::mpsc::channel::<()>();
        let (done_b_tx, done_b_rx) = std::sync::mpsc::channel::<()>();
        let (done_c_tx, done_c_rx) = std::sync::mpsc::channel::<()>();
        let (b_woken_tx, b_woken_rx) = std::sync::mpsc::channel::<()>();
        let (release_b_wake_tx, release_b_wake_rx) = std::sync::mpsc::channel::<()>();

        let env_a_ref = &env_a;
        let env_b_ref = &env_b;
        let snap_ref = &snap;

        let (res_a, res_b, res_c) = std::thread::scope(|scope| {
            let h_c = scope.spawn(move || {
                let ran = Cell::new(false);
                let tx = RefCell::new(Some(c_pinned_tx));
                let read_c = |_: Id, _: PairKind| {
                    if !ran.replace(true) {
                        if let Some(t) = tx.borrow_mut().take() {
                            let _ = t.send(());
                        }
                        let _ = release_c_rx.recv_timeout(BOUND);
                    }
                    Tri::True
                };
                let mut w = Worker::new(&env_a_ref.registry, snap_ref);
                let eval_res = env_a_ref.eval(s_se, node_c, &read_c, &mut w);
                let _ = done_c_tx.send(());
                (eval_res, local_pin_depth())
            });

            let h_a = scope.spawn(move || {
                let ran = Cell::new(false);
                let tx = RefCell::new(Some(a_pinned_tx));
                let term_res: RefCell<Option<sparkles_core::Result<_>>> = RefCell::new(None);
                let read_a = |v: Id, _: PairKind| {
                    if !ran.replace(true) {
                        if let Some(t) = tx.borrow_mut().take() {
                            let _ = t.send(());
                        }
                        if go_a_rx.recv_timeout(BOUND).is_ok() {
                            *term_res.borrow_mut() = Some(env_b_ref.term(v));
                        }
                    }
                    Tri::True
                };
                let mut w = Worker::new(&env_a_ref.registry, snap_ref);
                let eval_res = env_a_ref.eval(s_se, node_a, &read_a, &mut w);
                let _ = done_a_tx.send(());
                (eval_res, term_res.into_inner(), local_pin_depth())
            });

            let h_b = scope.spawn(move || {
                let ran = Cell::new(false);
                let tx = RefCell::new(Some(b_pinned_tx));
                let term_res: RefCell<Option<sparkles_core::Result<_>>> = RefCell::new(None);
                let read_b = |v: Id, _: PairKind| {
                    if !ran.replace(true) {
                        if let Some(t) = tx.borrow_mut().take() {
                            let _ = t.send(());
                        }
                        if go_b_rx.recv_timeout(BOUND).is_ok() {
                            *term_res.borrow_mut() = Some(env_a_ref.term(v));
                        }
                    }
                    Tri::True
                };
                let mut w = Worker::new(&env_b_ref.registry, snap_ref);
                let eval_res = env_b_ref.eval(s_se, node_b, &read_b, &mut w);
                let _ = done_b_tx.send(());
                (eval_res, term_res.into_inner(), local_pin_depth())
            });

            if a_pinned_rx.recv_timeout(BOUND).is_err()
                || b_pinned_rx.recv_timeout(BOUND).is_err()
                || c_pinned_rx.recv_timeout(BOUND).is_err()
            {
                cancel.store(true, Ordering::Relaxed);
                drop(go_a_tx);
                drop(go_b_tx);
                drop(release_c_tx);
                drop(release_b_wake_tx);
                let _ = h_a.join();
                let _ = h_b.join();
                let _ = h_c.join();
                panic!("workers failed to pin within {BOUND:?}");
            }

            // Drop both shard tables so only the three pinned payloads remain live, then
            // drain spare headroom on both roots to < 32 B.
            assert!(env_a.neigh_cache.reclaim_since(0));
            assert!(env_b.neigh_cache.reclaim_since(0));
            assert!(env_a.neigh_cache.live_payload_bytes() >= 3000);
            assert!(env_b.neigh_cache.live_payload_bytes() >= 1500);
            let mut drain_a = Vec::new();
            let mut drain_b = Vec::new();
            let mut step = 32 * 1024u64;
            while step >= 32 {
                while let Ok(r) = root_a.budget().reserve(step) {
                    drain_a.push(r);
                }
                while let Ok(r) = root_b.budget().reserve(step) {
                    drain_b.push(r);
                }
                step /= 2;
            }

            // Hold Thread B inside `wait_for_reader_release` AFTER Cache A's generation
            // advances (via Thread C releasing `nodeC`) while Thread B's `WaitNode` is
            // STILL linked in `WAIT_GRAPH`.
            let b_hook_released_cleanly = Arc::new(AtomicBool::new(false));
            env_a.neigh_cache.install_post_wake_hook(
                b_woken_tx,
                release_b_wake_rx,
                Arc::clone(&b_hook_released_cleanly),
            );

            // Step 1: let Thread B call `env_a.term(v)` and register `WaitNode(B -> A)`.
            let _ = go_b_tx.send(());
            drop(go_b_tx);
            let wait_deadline = std::time::Instant::now() + BOUND;
            while env_a.neigh_cache.wait_entries() == 0 {
                if std::time::Instant::now() >= wait_deadline {
                    cancel.store(true, Ordering::Relaxed);
                    drop(release_c_tx);
                    drop(release_b_wake_tx);
                    drop(go_a_tx);
                    let _ = h_a.join();
                    let _ = h_b.join();
                    let _ = h_c.join();
                    panic!("thread B did not enter wait_for_reader_release within {BOUND:?}");
                }
                std::thread::sleep(Duration::from_millis(1));
            }

            // Step 2: release independent third reader Thread C so it drops `nodeC` on
            // Cache A, freeing ~1.7 KiB and advancing Cache A's generation -> waking B
            // into the post-wake hook BEFORE B unlinks its `WaitNode`.
            let _ = release_c_tx.send(());
            drop(release_c_tx);
            let b_paused_with_stale_node = b_woken_rx.recv_timeout(BOUND).is_ok();
            if !b_paused_with_stale_node {
                cancel.store(true, Ordering::Relaxed);
                drop(release_b_wake_tx);
                drop(go_a_tx);
                let _ = h_a.join();
                let _ = h_b.join();
                let _ = h_c.join();
                panic!("thread B did not reach post-wake hook within {BOUND:?}");
            }
            // Confirm B's already-satisfied `WaitNode(B -> A)` is still linked!
            assert!(
                WAIT_GRAPH.lock().has_waiter_for(env_a.neigh_cache.id()),
                "thread B's WaitNode must still be linked while paused at post-wake hook"
            );

            // Step 3: release Thread A so it calls `env_b.term(v)` while B's stale
            // `WaitNode(B -> A)` is linked. Thread A must skip B's satisfied edge and
            // enter `env_b.neigh_cache.wait_for_reader_release` instead of refusing!
            let _ = go_a_tx.send(());
            drop(go_a_tx);
            let a_wait_deadline = std::time::Instant::now() + BOUND;
            let mut a_refused_early = false;
            let mut a_wait_poll_timed_out = false;
            while env_b.neigh_cache.wait_entries() == 0 {
                if done_a_rx.try_recv().is_ok() {
                    a_refused_early = true;
                    break;
                }
                if std::time::Instant::now() >= a_wait_deadline {
                    a_wait_poll_timed_out = true;
                    break;
                }
                std::thread::sleep(Duration::from_millis(1));
            }
            // Positive overlap proof BEFORE releasing B: both Thread B's stale `B -> A`
            // WaitNode and Thread A's newly linked `A -> B` WaitNode must coexist in
            // `WAIT_GRAPH` while B is still held at its post-wake hook.
            let overlap_confirmed = !a_refused_early
                && !a_wait_poll_timed_out
                && env_b.neigh_cache.wait_entries() > 0
                && {
                    let graph = WAIT_GRAPH.lock();
                    graph.has_waiter_for(env_a.neigh_cache.id())
                        && graph.has_waiter_for(env_b.neigh_cache.id())
                };

            // Step 4: release Thread B from the post-wake hook so it retries `env_a.term`
            // (succeeding with C's released credit), finishes `eval(nodeB)`, and drops
            // its pin on Cache B, waking Thread A so `env_b.term` succeeds too.
            let _ = release_b_wake_tx.send(());
            drop(release_b_wake_tx);

            let timed_out = (!a_refused_early && done_a_rx.recv_timeout(BOUND).is_err())
                || done_b_rx.recv_timeout(BOUND).is_err()
                || done_c_rx.recv_timeout(BOUND).is_err();
            if timed_out {
                cancel.store(true, Ordering::Relaxed);
            }
            let res_a = h_a.join().expect("thread A panicked");
            let res_b = h_b.join().expect("thread B panicked");
            let res_c = h_c.join().expect("thread C panicked");
            drop(drain_a);
            drop(drain_b);
            assert!(
                !timed_out,
                "stale-WaitNode fixture did not finish within {BOUND:?}"
            );
            assert!(
                !a_refused_early,
                "thread A should have waited on Cache B instead of refusing early on B's stale WaitNode: A={:?}",
                res_a.1
            );
            assert!(
                !a_wait_poll_timed_out,
                "coordinator timed out polling for thread A to enter Cache B wait"
            );
            assert!(
                overlap_confirmed,
                "thread A must enter Cache B wait while thread B's stale WaitNode(B -> A) is still linked"
            );
            assert!(
                b_hook_released_cleanly.load(Ordering::Acquire),
                "thread B's post-wake hook timed out instead of waiting for explicit coordinator release"
            );
            (res_a, res_b, res_c)
        });

        assert!(
            !cancel.load(Ordering::Relaxed),
            "passing path must complete without triggering cancellation"
        );
        let (eval_a, term_a, depth_a) = res_a;
        let (eval_b, term_b, depth_b) = res_b;
        let (eval_c, depth_c) = res_c;
        assert_eq!(eval_a.unwrap(), Tri::True);
        assert_eq!(eval_b.unwrap(), Tri::True);
        assert_eq!(eval_c.unwrap(), Tri::True);
        assert_eq!(depth_a, 0);
        assert_eq!(depth_b, 0);
        assert_eq!(depth_c, 0);
        assert!(
            term_a.expect("thread A must invoke B.term()").is_ok(),
            "thread A's B.term() must succeed after skipping B's stale satisfied WaitNode"
        );
        assert!(
            term_b.expect("thread B must invoke A.term()").is_ok(),
            "thread B's A.term() must succeed using Thread C's released credit"
        );
        assert_eq!(env_a.neigh_cache.live_bytes(), 0);
        assert_eq!(env_b.neigh_cache.live_bytes(), 0);
        assert!(
            !WAIT_GRAPH.lock().contains_cache(env_a.neigh_cache.id())
                && !WAIT_GRAPH.lock().contains_cache(env_b.neigh_cache.id()),
            "wait graph must unlink both Env A and Env B nodes on return"
        );
    }

    #[test]
    fn transitive_cycle_revalidates_intermediate_wait_satisfied_mid_traversal() {
        // Round 11 P2: 3-cache chain `A -> B -> C -> A` where an independent 4th reader
        // (Thread D) releases a distinct pinned entry on Cache C AFTER `would_deadlock`
        // accepts the intermediate `B -> C` hop and BEFORE it inspects `C -> A`. Path
        // revalidation must detect that `B -> C` became satisfied mid-traversal, restart
        // the search instead of refusing Thread A, and allow all three decodes to succeed.
        const BOUND: Duration = Duration::from_secs(5);
        let mut ttl = String::new();
        for node in ["nodeA", "nodeB", "nodeC", "nodeD"] {
            ttl.push_str(&format!("ex:{node}"));
            for i in 1..=200 {
                if i == 1 {
                    ttl.push_str(&format!(" ex:p ex:v{i}"));
                } else {
                    ttl.push_str(&format!(" , ex:v{i}"));
                }
            }
            ttl.push_str(" .\n");
        }
        ttl.push_str("ex:v1 ex:tag 1 .\n");
        let snap = make_store(&ttl);
        let schema = make_schema(
            "ex:S { ex:p @ex:Ref {1,250} }\n\
             ex:Ref { ex:tag xsd:integer {1,1} }",
        );
        let data = DataGraph::new(snap.clone(), None, &[], &[]).unwrap();
        let limit = 64 * 1024;
        let cancel = Arc::new(AtomicBool::new(false));
        let opts = ValidateOptions {
            parallel: true,
            timeout: None,
            deadline: None,
            cancel: Some(Arc::clone(&cancel)),
            selector_query: Some(QueryOptions {
                max_memory_bytes: Some(limit),
                ..Default::default()
            }),
            ..Default::default()
        };

        let root_a = crate::shapemap::output_root(&snap, &opts, None).unwrap();
        let env_a = Env::from_compiled(&schema, &snap, &data, Vec::new(), &opts, &root_a);
        let root_b = crate::shapemap::output_root(&snap, &opts, None).unwrap();
        let env_b = Env::from_compiled(&schema, &snap, &data, Vec::new(), &opts, &root_b);
        let root_c = crate::shapemap::output_root(&snap, &opts, None).unwrap();
        let env_c = Env::from_compiled(&schema, &snap, &data, Vec::new(), &opts, &root_c);
        assert_ne!(env_a.neigh_cache.id(), env_b.neigh_cache.id());
        assert_ne!(env_b.neigh_cache.id(), env_c.neigh_cache.id());
        assert_ne!(env_a.neigh_cache.id(), env_c.neigh_cache.id());

        let s_se = schema.ir().pairs[schema.label(&format!("{EX}S")).unwrap().index()].se;
        let node_a = iri_id(&snap, "nodeA");
        let node_b = iri_id(&snap, "nodeB");
        let node_c = iri_id(&snap, "nodeC");
        let node_d = iri_id(&snap, "nodeD");
        let allow_all = |_: Id, _: PairKind| Tri::True;

        // Warm A (`nodeA`), B (`nodeB`), and C (`nodeC` + `nodeD`, two distinct entries).
        let mut w_warm_a = Worker::new(&env_a.registry, &snap);
        assert_eq!(
            env_a.eval(s_se, node_a, &allow_all, &mut w_warm_a).unwrap(),
            Tri::True
        );
        let mut w_warm_b = Worker::new(&env_b.registry, &snap);
        assert_eq!(
            env_b.eval(s_se, node_b, &allow_all, &mut w_warm_b).unwrap(),
            Tri::True
        );
        let mut w_warm_c = Worker::new(&env_c.registry, &snap);
        assert_eq!(
            env_c.eval(s_se, node_c, &allow_all, &mut w_warm_c).unwrap(),
            Tri::True
        );
        assert_eq!(
            env_c.eval(s_se, node_d, &allow_all, &mut w_warm_c).unwrap(),
            Tri::True
        );
        assert_eq!(env_c.neigh_cache.entry_count(), 2);

        let (a_pinned_tx, a_pinned_rx) = std::sync::mpsc::channel::<()>();
        let (b_pinned_tx, b_pinned_rx) = std::sync::mpsc::channel::<()>();
        let (c_pinned_tx, c_pinned_rx) = std::sync::mpsc::channel::<()>();
        let (d_pinned_tx, d_pinned_rx) = std::sync::mpsc::channel::<()>();
        let (go_a_tx, go_a_rx) = std::sync::mpsc::channel::<()>();
        let (go_b_tx, go_b_rx) = std::sync::mpsc::channel::<()>();
        let (go_c_tx, go_c_rx) = std::sync::mpsc::channel::<()>();
        let (release_d_tx, release_d_rx) = std::sync::mpsc::channel::<()>();
        let (done_a_tx, done_a_rx) = std::sync::mpsc::channel::<()>();
        let (done_b_tx, done_b_rx) = std::sync::mpsc::channel::<()>();
        let (done_c_tx, done_c_rx) = std::sync::mpsc::channel::<()>();
        let (done_d_tx, done_d_rx) = std::sync::mpsc::channel::<()>();
        let (hop_hit_tx, hop_hit_rx) = std::sync::mpsc::channel::<()>();
        let (hop_resume_tx, hop_resume_rx) = std::sync::mpsc::channel::<()>();
        let hop_resumed_cleanly = Arc::new(AtomicBool::new(false));

        struct ClearHopHook(u64);
        impl Drop for ClearHopHook {
            fn drop(&mut self) {
                let mut slot = AFTER_HOP_HOOK.lock();
                if slot.as_ref().is_some_and(|(id, ..)| *id == self.0) {
                    slot.take();
                }
            }
        }
        let _clear_hook = ClearHopHook(env_c.neigh_cache.id());

        let env_a_ref = &env_a;
        let env_b_ref = &env_b;
        let env_c_ref = &env_c;
        let snap_ref = &snap;

        let (res_a, res_b, res_c, res_d) = std::thread::scope(|scope| {
            let h_d = scope.spawn(move || {
                let ran = Cell::new(false);
                let tx = RefCell::new(Some(d_pinned_tx));
                let read_d = |_: Id, _: PairKind| {
                    if !ran.replace(true) {
                        if let Some(t) = tx.borrow_mut().take() {
                            let _ = t.send(());
                        }
                        let _ = release_d_rx.recv_timeout(BOUND);
                    }
                    Tri::True
                };
                let mut w = Worker::new(&env_c_ref.registry, snap_ref);
                let eval_res = env_c_ref.eval(s_se, node_d, &read_d, &mut w);
                let _ = done_d_tx.send(());
                (eval_res, local_pin_depth())
            });

            let h_c = scope.spawn(move || {
                let ran = Cell::new(false);
                let tx = RefCell::new(Some(c_pinned_tx));
                let term_res: RefCell<Option<sparkles_core::Result<_>>> = RefCell::new(None);
                let read_c = |v: Id, _: PairKind| {
                    if !ran.replace(true) {
                        if let Some(t) = tx.borrow_mut().take() {
                            let _ = t.send(());
                        }
                        if go_c_rx.recv_timeout(BOUND).is_ok() {
                            *term_res.borrow_mut() = Some(env_a_ref.term(v));
                        }
                    }
                    Tri::True
                };
                let mut w = Worker::new(&env_c_ref.registry, snap_ref);
                let eval_res = env_c_ref.eval(s_se, node_c, &read_c, &mut w);
                let _ = done_c_tx.send(());
                (eval_res, term_res.into_inner(), local_pin_depth())
            });

            let h_b = scope.spawn(move || {
                let ran = Cell::new(false);
                let tx = RefCell::new(Some(b_pinned_tx));
                let term_res: RefCell<Option<sparkles_core::Result<_>>> = RefCell::new(None);
                let read_b = |v: Id, _: PairKind| {
                    if !ran.replace(true) {
                        if let Some(t) = tx.borrow_mut().take() {
                            let _ = t.send(());
                        }
                        if go_b_rx.recv_timeout(BOUND).is_ok() {
                            *term_res.borrow_mut() = Some(env_c_ref.term(v));
                        }
                    }
                    Tri::True
                };
                let mut w = Worker::new(&env_b_ref.registry, snap_ref);
                let eval_res = env_b_ref.eval(s_se, node_b, &read_b, &mut w);
                let _ = done_b_tx.send(());
                (eval_res, term_res.into_inner(), local_pin_depth())
            });

            let h_a = scope.spawn(move || {
                let ran = Cell::new(false);
                let tx = RefCell::new(Some(a_pinned_tx));
                let term_res: RefCell<Option<sparkles_core::Result<_>>> = RefCell::new(None);
                let read_a = |v: Id, _: PairKind| {
                    if !ran.replace(true) {
                        if let Some(t) = tx.borrow_mut().take() {
                            let _ = t.send(());
                        }
                        if go_a_rx.recv_timeout(BOUND).is_ok() {
                            *term_res.borrow_mut() = Some(env_b_ref.term(v));
                        }
                    }
                    Tri::True
                };
                let mut w = Worker::new(&env_a_ref.registry, snap_ref);
                let eval_res = env_a_ref.eval(s_se, node_a, &read_a, &mut w);
                let _ = done_a_tx.send(());
                (eval_res, term_res.into_inner(), local_pin_depth())
            });

            if a_pinned_rx.recv_timeout(BOUND).is_err()
                || b_pinned_rx.recv_timeout(BOUND).is_err()
                || c_pinned_rx.recv_timeout(BOUND).is_err()
                || d_pinned_rx.recv_timeout(BOUND).is_err()
            {
                cancel.store(true, Ordering::Relaxed);
                drop(go_a_tx);
                drop(go_b_tx);
                drop(go_c_tx);
                drop(release_d_tx);
                drop(hop_resume_tx);
                let _ = h_a.join();
                let _ = h_b.join();
                let _ = h_c.join();
                let _ = h_d.join();
                panic!("workers failed to pin within {BOUND:?}");
            }

            assert!(env_a.neigh_cache.reclaim_since(0));
            assert!(env_b.neigh_cache.reclaim_since(0));
            assert!(env_c.neigh_cache.reclaim_since(0));
            let mut drain_a = Vec::new();
            let mut drain_b = Vec::new();
            let mut drain_c = Vec::new();
            let mut step = 32 * 1024u64;
            while step >= 32 {
                while let Ok(r) = root_a.budget().reserve(step) {
                    drain_a.push(r);
                }
                while let Ok(r) = root_b.budget().reserve(step) {
                    drain_b.push(r);
                }
                while let Ok(r) = root_c.budget().reserve(step) {
                    drain_c.push(r);
                }
                step /= 2;
            }

            // Step 1: establish the live two-hop chain `B -> C -> A` in `WAIT_GRAPH`.
            let _ = go_c_tx.send(());
            drop(go_c_tx);
            let _ = go_b_tx.send(());
            drop(go_b_tx);
            let chain_deadline = std::time::Instant::now() + BOUND;
            while env_a.neigh_cache.wait_entries() == 0 || env_c.neigh_cache.wait_entries() == 0 {
                if std::time::Instant::now() >= chain_deadline {
                    cancel.store(true, Ordering::Relaxed);
                    drop(go_a_tx);
                    drop(release_d_tx);
                    drop(hop_resume_tx);
                    let _ = h_a.join();
                    let _ = h_b.join();
                    let _ = h_c.join();
                    let _ = h_d.join();
                    panic!(
                        "threads B and C did not establish B -> C -> A wait chain within {BOUND:?}"
                    );
                }
                std::thread::sleep(Duration::from_millis(1));
            }
            let c_gen_before_d = env_c.neigh_cache.reclaim_generation();

            // Step 2: arm the mid-traversal hook right after `would_deadlock` accepts
            // the intermediate `B -> C` hop (before inspecting `C -> A`), then start A.
            *AFTER_HOP_HOOK.lock() = Some((
                env_c.neigh_cache.id(),
                hop_hit_tx,
                hop_resume_rx,
                Arc::clone(&hop_resumed_cleanly),
            ));
            let _ = go_a_tx.send(());
            drop(go_a_tx);

            let hop_hit = hop_hit_rx.recv_timeout(BOUND).is_ok();
            if !hop_hit {
                cancel.store(true, Ordering::Relaxed);
                drop(release_d_tx);
                drop(hop_resume_tx);
                let _ = h_a.join();
                let _ = h_b.join();
                let _ = h_c.join();
                let _ = h_d.join();
                panic!("thread A did not hit intermediate B -> C traversal hook within {BOUND:?}");
            }

            // Step 3: while Thread A is paused mid-traversal (after accepting `B -> C`
            // and before checking `C -> A`), release Thread D so it drops `nodeD` on
            // Cache C and advances Cache C's generation, satisfying `B -> C`.
            let _ = release_d_tx.send(());
            drop(release_d_tx);
            let d_finished = done_d_rx.recv_timeout(BOUND).is_ok();
            let c_gen_advanced = env_c.neigh_cache.reclaim_generation() != c_gen_before_d;

            // Step 4: resume Thread A's `would_deadlock` traversal. Path revalidation
            // must observe `B -> C` is now satisfied, restart the search, and allow A
            // to wait instead of refusing.
            let _ = hop_resume_tx.send(());
            drop(hop_resume_tx);

            let timed_out = !d_finished
                || done_a_rx.recv_timeout(BOUND).is_err()
                || done_b_rx.recv_timeout(BOUND).is_err()
                || done_c_rx.recv_timeout(BOUND).is_err();
            if timed_out {
                cancel.store(true, Ordering::Relaxed);
            }
            let res_a = h_a.join().expect("thread A panicked");
            let res_b = h_b.join().expect("thread B panicked");
            let res_c = h_c.join().expect("thread C panicked");
            let res_d = h_d.join().expect("thread D panicked");
            drop(drain_a);
            drop(drain_b);
            drop(drain_c);
            assert!(
                !timed_out,
                "3-cache mid-traversal satisfaction fixture did not finish within {BOUND:?}"
            );
            assert!(
                c_gen_advanced,
                "thread D must advance Cache C's generation before traversal resumes"
            );
            assert!(
                hop_resumed_cleanly.load(Ordering::Acquire),
                "mid-traversal hook timed out instead of receiving explicit coordinator resume"
            );
            (res_a, res_b, res_c, res_d)
        });

        assert!(
            !cancel.load(Ordering::Relaxed),
            "passing path must complete without triggering cancellation"
        );
        let (eval_a, term_a, depth_a) = res_a;
        let (eval_b, term_b, depth_b) = res_b;
        let (eval_c, term_c, depth_c) = res_c;
        let (eval_d, depth_d) = res_d;
        assert_eq!(eval_a.unwrap(), Tri::True);
        assert_eq!(eval_b.unwrap(), Tri::True);
        assert_eq!(eval_c.unwrap(), Tri::True);
        assert_eq!(eval_d.unwrap(), Tri::True);
        assert_eq!(depth_a, 0);
        assert_eq!(depth_b, 0);
        assert_eq!(depth_c, 0);
        assert_eq!(depth_d, 0);
        assert!(
            term_a.expect("thread A must invoke B.term()").is_ok(),
            "thread A's B.term() must succeed after revalidating satisfied B -> C hop"
        );
        assert!(
            term_b.expect("thread B must invoke C.term()").is_ok(),
            "thread B's C.term() must succeed using Thread D's released credit"
        );
        assert!(
            term_c.expect("thread C must invoke A.term()").is_ok(),
            "thread C's A.term() must succeed after Thread A releases its pin on A"
        );
        assert_eq!(env_a.neigh_cache.live_bytes(), 0);
        assert_eq!(env_b.neigh_cache.live_bytes(), 0);
        assert_eq!(env_c.neigh_cache.live_bytes(), 0);
        assert!(
            !WAIT_GRAPH.lock().contains_cache(env_a.neigh_cache.id())
                && !WAIT_GRAPH.lock().contains_cache(env_b.neigh_cache.id())
                && !WAIT_GRAPH.lock().contains_cache(env_c.neigh_cache.id()),
            "wait graph must unlink all three cache nodes on return"
        );
    }

    #[test]
    fn raw_env_one_of_rejects_flow_eligibility_without_reserving_scratch() {
        // Round 6 P2 #2: on a raw `Env::new` (no `CompiledSchema` precomputed slice),
        // `is_flat_each_of_checked` must inspect the root operator first so a large
        // `OneOf` shape is rejected with zero scratch reservation instead of reserving
        // `ntc + nte * (1 + size_of::<TeId>())` bytes under a tight OutputBudget.
        let mut branches = String::new();
        for i in 0..200 {
            if i > 0 {
                branches.push_str(" | ");
            }
            branches.push_str(&format!("ex:p{i} xsd:integer {{1,1}}"));
        }
        let schema = make_schema(&format!("ex:BigOneOf {{ ({branches}) }}"));
        assert_ne!(schema.ir().shapes[0].class, crate::ir::ShapeClass::Flat);
        // Unchecked scratch would need `200 + 201 * 5 = 1205 B`.
        let ntc = schema.ir().shapes[0].tcs.len();
        let nte = schema.ir().shapes[0].te.len();
        assert!(ntc + nte * (1 + std::mem::size_of::<crate::ir::TeId>()) > 1000);

        let snap = make_store("ex:n ex:p0 1 .\n");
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
        assert_eq!(env.precomputed_flat_each_of(ShapeId(0)), None);

        // Drain spare budget down to 64 B free — far smaller than the >1 KiB eligibility
        // scratch, yet enough for `OneOf` matching when root inspection avoids reserving it.
        let free_now = {
            let mut lo = 0u64;
            let mut hi = limit;
            while lo < hi {
                let mid = lo + (hi - lo).div_ceil(2);
                if let Ok(r) = root.budget().reserve(mid) {
                    drop(r);
                    lo = mid;
                } else {
                    hi = mid - 1;
                }
            }
            lo
        };
        let _hold = root.budget().reserve(free_now - 64).unwrap();
        let kind = schema.label(&format!("{EX}BigOneOf")).unwrap();
        let se = schema.ir().pairs[kind.index()].se;
        let read = |_: Id, _: PairKind| Tri::True;
        let mut w = Worker::new(&env.registry, &snap);
        assert_eq!(
            env.eval(se, iri_id(&snap, "n"), &read, &mut w).unwrap(),
            Tri::True,
            "raw Env::new OneOf must conform under 64 B headroom without reserving eligibility scratch"
        );
    }
}
