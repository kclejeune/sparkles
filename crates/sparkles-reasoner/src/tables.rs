//! The cache of derived tables of query-time reasoning (spec F17 §6.1).
//!
//! A table is what one demand of a query derived: the facts of the session that answered
//! it, which hold every fact the demand matches and possibly more, all entailed. The cache
//! keys a table by the view it was derived from (the generation instance, the commit, the
//! mask of a view that hides triples and the input graphs the caller reads), the digest
//! of the rules, the demand with its constants, and a hash of its sorted seeds. A later
//! query on the same view with the same demand reads the table instead of deriving it.
//!
//! The cache is process-wide and in memory, bounded by a calibrated retained-byte estimate
//! ([`set_capacity`]), and evicts entries when occupancy exceeds the effective budget.
//! Retained accounting tracks deduplicated `Arc<Table>` and `Chunk` allocations (including
//! spare `Vec` capacity), local-term key buffers and their capacities, cache-key `String`
//! capacities, hash-table bucket capacities, and conservative per-allocation allocator
//! metadata. Eviction prefers unborrowed entries so memory is reclaimed immediately,
//! shrinks oversized hash tables when that alone restores the budget, and counts evicted
//! tables or chunks still pinned by callers against the eviction allowance until those
//! callers drop them. A table carries the keys of the IRIs and literals its facts hold
//! that the store does not have, so that a later session gives them its own ids. Tables
//! whose facts hold a blank node a rule made are not cached, since such a node belongs to
//! the session that made it.

use hashbrown::HashMap;
use parking_lot::Mutex;
use rustc_hash::{FxBuildHasher, FxHashSet};
use sparkles_budget::sizes::{table_bytes_for, table_capacity};
use std::cmp::Reverse;
use std::collections::BinaryHeap;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Weak};

/// The cache's capacity by default: 256 MiB of retained-table estimates.
pub const DEFAULT_CAPACITY: u64 = 256 << 20;

/// Conservative allocator metadata and alignment overhead charged per non-empty heap
/// allocation (covers glibc chunk headers/alignment and typical small-class allocator
/// metadata).
const ALLOC_METADATA_BYTES: u64 = 16;

/// Exact layout of `std::sync::Arc`'s heap allocation (`ArcInner<T>`).
#[repr(C)]
struct ArcInnerLayout<T> {
    strong: AtomicUsize,
    weak: AtomicUsize,
    data: T,
}

#[inline]
fn alloc_bytes(requested: usize) -> u64 {
    if requested == 0 {
        0
    } else {
        (requested as u64).saturating_add(ALLOC_METADATA_BYTES)
    }
}

#[inline]
fn vec_bytes<T>(cap: usize) -> u64 {
    alloc_bytes(cap.saturating_mul(std::mem::size_of::<T>()))
}

#[inline]
fn arc_box_bytes<T>() -> u64 {
    alloc_bytes(std::mem::size_of::<ArcInnerLayout<T>>())
}

#[inline]
fn min_map_bytes<K, V>(len: usize) -> u64 {
    alloc_bytes(table_bytes_for::<(K, V)>(table_capacity(len)))
}

type CacheMap<K, V> = HashMap<K, V, FxBuildHasher>;

/// A chunk of a session's facts, shared by the tables made from the session.
pub(crate) type Chunk = Arc<Vec<[u64; 3]>>;

/// Estimated retained heap of one shared [`Chunk`]: its `Arc` allocation plus the backing
/// `Vec<[u64; 3]>` capacity (including spare capacity) and allocator metadata.
fn chunk_bytes(chunk: &Chunk) -> u64 {
    arc_box_bytes::<Vec<[u64; 3]>>().saturating_add(vec_bytes::<[u64; 3]>(chunk.capacity()))
}

/// What a table holds: the facts, in chunks.
pub(crate) struct Table {
    /// A borrower can outlive eviction. Keep the shared credit on the table.
    pub(crate) lease: std::sync::OnceLock<sparkles_budget::MemoryLease>,
    pub chunks: Vec<Chunk>,
    /// Fixed-seed stage checkpoints retain intermediate rows and their proofs.
    pub records: Option<Box<crate::tier::records::Records>>,
    /// the session's local ids of the facts' terms the store does not have, with keys
    pub keys: Vec<(u64, Vec<u8>)>,
    /// Optional pre-indexed shared overlay for store-stable default-graph facts.
    pub overlay: Option<Arc<sparkles_core::store::SharedOverlay>>,
    /// Exact count of distinct facts matching the cached demand key, when known.
    pub exact_count: Option<u64>,
}

impl Table {
    pub fn facts(&self) -> impl Iterator<Item = &[u64; 3]> {
        self.chunks.iter().flat_map(|c| c.iter())
    }

    /// Additional internal `Arc` reference to `chunk` held by `self.overlay.facts` when
    /// it aliases `chunk`, so cache refcount accounting does not mistake the table's own
    /// overlay handle for an external live reader.
    fn overlay_chunk_ref(&self, chunk: &Chunk) -> usize {
        usize::from(
            self.overlay
                .as_ref()
                .is_some_and(|o| Arc::ptr_eq(&o.facts, chunk)),
        )
    }

    /// Estimated retained heap directly owned by this `Arc<Table>`, excluding the payloads
    /// of its shared [`Chunk`]s (counted separately with deduplication).
    fn own_bytes(&self) -> u64 {
        let key_bufs = self
            .keys
            .iter()
            .map(|(_, k)| vec_bytes::<u8>(k.capacity()))
            .fold(0u64, u64::saturating_add);
        let overlay_bytes = self.overlay.as_ref().map_or(0, |o| {
            arc_box_bytes::<sparkles_core::store::SharedOverlay>().saturating_add(o.delta_bytes())
        });
        arc_box_bytes::<Table>()
            .saturating_add(vec_bytes::<Chunk>(self.chunks.capacity()))
            .saturating_add(vec_bytes::<(u64, Vec<u8>)>(self.keys.capacity()))
            .saturating_add(key_bufs)
            .saturating_add(overlay_bytes)
            .saturating_add(
                self.records
                    .as_ref()
                    .map_or(0, |r| alloc_bytes(size_of_val(&**r) + r.bytes())),
            )
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct Key {
    /// the view: generation instance, commit, mask, input graphs
    pub view: String,
    /// the rules
    pub digest: u64,
    /// the demand: its adornment and constants
    pub demand: String,
    /// the sorted seeds: their number and a hash
    pub seeds: (usize, u64),
}

impl Key {
    fn heap_bytes(&self) -> u64 {
        vec_bytes::<u8>(self.view.capacity())
            .saturating_add(vec_bytes::<u8>(self.demand.capacity()))
    }
}

struct Entry {
    table: Arc<Table>,
    key_bytes: u64,
    used: u64,
}

#[derive(Clone, Copy, Eq, Ord, PartialEq, PartialOrd)]
struct Victim {
    borrowed: bool,
    used: u64,
}

struct SharedHold {
    refs: usize,
    bytes: u64,
}

struct EvictedHold<T> {
    weak: Weak<T>,
    bytes: u64,
}

/// Every live allocation has at most one weak record and is charged in either the
/// active or the evicted maps. The Weak reserves the address while it is indexed.
struct Evicted<T> {
    holds: CacheMap<usize, EvictedHold<T>>,
    payload_bytes: u64,
}

impl<T> Default for Evicted<T> {
    fn default() -> Self {
        Self {
            holds: CacheMap::default(),
            payload_bytes: 0,
        }
    }
}

impl<T> Evicted<T> {
    fn bytes(&self) -> u64 {
        self.payload_bytes
            .saturating_add(alloc_bytes(self.holds.allocation_size()))
    }

    fn min_bytes(&self) -> u64 {
        self.payload_bytes
            .saturating_add(min_map_bytes::<usize, EvictedHold<T>>(self.holds.len()))
    }

    fn remember(&mut self, weak: Weak<T>, bytes: u64) {
        let ptr = weak.as_ptr() as usize;
        if weak.strong_count() > 0
            && let hashbrown::hash_map::Entry::Vacant(entry) = self.holds.entry(ptr)
        {
            entry.insert(EvictedHold { weak, bytes });
            self.payload_bytes = self.payload_bytes.saturating_add(bytes);
        }
    }

    fn forget(&mut self, ptr: usize) {
        if let Some(hold) = self.holds.remove(&ptr) {
            self.payload_bytes = self.payload_bytes.saturating_sub(hold.bytes);
            self.compact();
        }
    }

    fn prune(&mut self) {
        self.holds.retain(|_, hold| {
            if hold.weak.strong_count() > 0 {
                true
            } else {
                self.payload_bytes = self.payload_bytes.saturating_sub(hold.bytes);
                false
            }
        });
        self.compact();
    }

    fn compact(&mut self) {
        if alloc_bytes(self.holds.allocation_size())
            > min_map_bytes::<usize, EvictedHold<T>>(self.holds.len()).saturating_mul(4)
        {
            self.holds.shrink_to_fit();
        }
    }

    fn shrink_to_fit(&mut self) {
        self.holds.shrink_to_fit();
    }
}

#[derive(Default)]
struct Inner {
    map: CacheMap<Key, Entry>,
    /// Distinct `Arc<Table>` allocations retained by `map`, keyed by `Arc::as_ptr as usize`.
    tables: CacheMap<usize, SharedHold>,
    /// Distinct `Chunk` allocations retained by `tables`, keyed by `Arc::as_ptr as usize`.
    chunks: CacheMap<usize, SharedHold>,
    /// Sum of `Key::heap_bytes` across entries currently in `map`.
    key_bytes: u64,
    /// Sum of `Table::own_bytes` across distinct tables currently in `tables`.
    table_bytes: u64,
    /// Sum of `chunk_bytes` across distinct chunks currently in `chunks`.
    chunk_bytes: u64,
    /// Evicted tables and chunks still kept alive by external callers.
    evicted_tables: Evicted<Table>,
    evicted_chunks: Evicted<Vec<[u64; 3]>>,
    tick: u64,
}

impl Inner {
    fn payload_bytes(&self) -> u64 {
        self.key_bytes
            .saturating_add(self.table_bytes)
            .saturating_add(self.chunk_bytes)
    }

    fn map_overhead_bytes(&self) -> u64 {
        alloc_bytes(self.map.allocation_size())
            .saturating_add(alloc_bytes(self.tables.allocation_size()))
            .saturating_add(alloc_bytes(self.chunks.allocation_size()))
    }

    fn min_map_overhead_bytes(&self) -> u64 {
        min_map_bytes::<Key, Entry>(self.map.len())
            .saturating_add(min_map_bytes::<usize, SharedHold>(self.tables.len()))
            .saturating_add(min_map_bytes::<usize, SharedHold>(self.chunks.len()))
    }

    fn retained_bytes(&self) -> u64 {
        if self.map.is_empty() {
            return 0;
        }
        self.payload_bytes()
            .saturating_add(self.map_overhead_bytes())
    }

    fn shrink_maps(&mut self) {
        self.map.shrink_to_fit();
        self.tables.shrink_to_fit();
        self.chunks.shrink_to_fit();
    }

    fn reset_maps(&mut self) {
        self.map = CacheMap::default();
        self.tables = CacheMap::default();
        self.chunks = CacheMap::default();
        self.key_bytes = 0;
        self.table_bytes = 0;
        self.chunk_bytes = 0;
    }

    fn clear_all(&mut self) {
        self.reset_maps();
        self.evicted_tables = Evicted::default();
        self.evicted_chunks = Evicted::default();
    }

    fn retain_table(&mut self, table: &Arc<Table>) {
        let tptr = Arc::as_ptr(table) as usize;
        if let Some(hold) = self.tables.get_mut(&tptr) {
            hold.refs += 1;
            return;
        }
        self.evicted_tables.forget(tptr);
        let own = table.own_bytes();
        self.tables.insert(
            tptr,
            SharedHold {
                refs: 1,
                bytes: own,
            },
        );
        self.table_bytes = self.table_bytes.saturating_add(own);
        for chunk in &table.chunks {
            let cptr = Arc::as_ptr(chunk) as usize;
            let refs = 1 + table.overlay_chunk_ref(chunk);
            if let Some(chold) = self.chunks.get_mut(&cptr) {
                chold.refs += refs;
            } else {
                self.evicted_chunks.forget(cptr);
                let cb = chunk_bytes(chunk);
                self.chunks.insert(cptr, SharedHold { refs, bytes: cb });
                self.chunk_bytes = self.chunk_bytes.saturating_add(cb);
            }
        }
    }

    fn release_table(&mut self, table: Arc<Table>) {
        let tptr = Arc::as_ptr(&table) as usize;
        let hold = self.tables.get_mut(&tptr).expect("retained table");
        hold.refs -= 1;
        if hold.refs > 0 {
            return;
        }
        let own = hold.bytes;
        self.tables.remove(&tptr);
        self.table_bytes = self.table_bytes.saturating_sub(own);

        let table_held = Arc::strong_count(&table) > 1;
        let table_weak = table_held.then(|| Arc::downgrade(&table));
        let mut candidate_chunks = smallvec::SmallVec::<[_; 8]>::new();
        for chunk in &table.chunks {
            let cptr = Arc::as_ptr(chunk) as usize;
            let hold = self.chunks.get_mut(&cptr).expect("retained chunk");
            let refs = 1 + table.overlay_chunk_ref(chunk);
            hold.refs -= refs;
            if hold.refs == 0 {
                let bytes = hold.bytes;
                self.chunks.remove(&cptr);
                self.chunk_bytes = self.chunk_bytes.saturating_sub(bytes);
                if table_held || Arc::strong_count(chunk) > refs {
                    candidate_chunks.push((Arc::downgrade(chunk), bytes));
                }
            }
        }
        // Check the weak counts after dropping the cache's last strong table reference.
        drop(table);
        if let Some(weak) = table_weak {
            self.evicted_tables.remember(weak, own);
        }
        for (weak, bytes) in candidate_chunks {
            self.evicted_chunks.remember(weak, bytes);
        }
    }

    fn is_externally_held(
        &self,
        table: &Arc<Table>,
        admission: Option<&AdmissionFootprint>,
    ) -> bool {
        let tptr = Arc::as_ptr(table) as usize;
        let incoming_table = usize::from(admission.is_some_and(|plan| plan.incoming_table == tptr));
        if Arc::strong_count(table) > self.tables[&tptr].refs + incoming_table {
            return true;
        }
        table.chunks.iter().any(|chunk| {
            let ptr = Arc::as_ptr(chunk) as usize;
            let external = Arc::strong_count(chunk).saturating_sub(self.chunks[&ptr].refs);
            external > 0
                && external
                    > admission
                        .and_then(|plan| plan.chunks.get(&ptr))
                        .copied()
                        .unwrap_or(0)
        })
    }

    fn prune_evicted_held(&mut self) {
        self.evicted_tables.prune();
        self.evicted_chunks.prune();
    }

    fn caller_held_evicted_bytes(&self) -> u64 {
        self.evicted_tables
            .bytes()
            .saturating_add(self.evicted_chunks.bytes())
    }

    fn total_bytes(&self) -> u64 {
        self.retained_bytes()
            .saturating_add(self.caller_held_evicted_bytes())
    }

    /// Minimum total charge with the candidate and every other borrowed entry. Compute
    /// this before changing any ownership, including when an equal key is replaced.
    fn admission_victims(
        &self,
        key: &Key,
        table: &Arc<Table>,
        cap: u64,
    ) -> Option<Vec<Reverse<Victim>>> {
        let replacement = self.map.get(key);
        let mut footprint = AdmissionFootprint {
            incoming_table: Arc::as_ptr(table) as usize,
            ..AdmissionFootprint::default()
        };
        footprint.add_entry(
            replacement.map_or_else(|| key.heap_bytes(), |e| e.key_bytes),
            table,
        );
        // The incoming handle becomes a cached reference, as do its chunk
        // references when this is the first cached key for its table.
        if !self.tables.contains_key(&footprint.incoming_table) {
            for chunk in &table.chunks {
                *footprint
                    .chunks
                    .get_mut(&(Arc::as_ptr(chunk) as usize))
                    .expect("candidate chunk") += 1 + table.overlay_chunk_ref(chunk);
            }
        }
        let mut victims = Vec::new();
        for entry in self.map.values() {
            if replacement.is_some_and(|replaced| entry.used == replaced.used) {
                continue;
            }
            if self.is_externally_held(&entry.table, Some(&footprint)) {
                footprint.add_entry(entry.key_bytes, &entry.table);
            } else {
                victims.push(Reverse(Victim {
                    borrowed: false,
                    used: entry.used,
                }));
            }
        }
        footprint.bytes = footprint
            .bytes
            .saturating_add(min_map_bytes::<Key, Entry>(footprint.entries))
            .saturating_add(min_map_bytes::<usize, SharedHold>(footprint.tables.len()))
            .saturating_add(min_map_bytes::<usize, SharedHold>(footprint.chunks.len()));

        // Charge evicted allocations only if the candidate does not move them back into
        // the cache. Include any new caller holds caused by displacing the existing entry.
        let mut evicted_tables = 0usize;
        let mut evicted_chunks = 0usize;
        for (&ptr, hold) in &self.evicted_tables.holds {
            if footprint.tables.insert(ptr) {
                footprint.bytes = footprint.bytes.saturating_add(hold.bytes);
                evicted_tables += 1;
            }
        }
        for (&ptr, hold) in &self.evicted_chunks.holds {
            if footprint.charge_chunk(ptr) {
                footprint.bytes = footprint.bytes.saturating_add(hold.bytes);
                evicted_chunks += 1;
            }
        }
        if let Some(entry) = replacement {
            let old = &entry.table;
            let ptr = Arc::as_ptr(old) as usize;
            let table_held = Arc::strong_count(old) > self.tables[&ptr].refs;
            if table_held && footprint.tables.insert(ptr) {
                footprint.bytes = footprint.bytes.saturating_add(self.tables[&ptr].bytes);
                evicted_tables += 1;
            }
            for chunk in &old.chunks {
                let ptr = Arc::as_ptr(chunk) as usize;
                let hold = &self.chunks[&ptr];
                if (table_held || Arc::strong_count(chunk) > hold.refs)
                    && footprint.charge_chunk(ptr)
                {
                    footprint.bytes = footprint.bytes.saturating_add(hold.bytes);
                    evicted_chunks += 1;
                }
            }
        }
        let minimum = footprint
            .bytes
            .saturating_add(min_map_bytes::<usize, EvictedHold<Table>>(evicted_tables))
            .saturating_add(min_map_bytes::<usize, EvictedHold<Vec<[u64; 3]>>>(
                evicted_chunks,
            ));
        (minimum <= cap).then_some(victims)
    }

    fn remove_at_tick(&mut self, tick: u64) {
        let (_, entry) = self
            .map
            .extract_if(|_, entry| entry.used == tick)
            .next()
            .expect("victim is cached");
        self.key_bytes = self.key_bytes.saturating_sub(entry.key_bytes);
        self.release_table(entry.table);
    }
}

#[derive(Default)]
struct AdmissionFootprint {
    incoming_table: usize,
    entries: usize,
    bytes: u64,
    tables: FxHashSet<usize>,
    /// Distinct chunk addresses and the number of new cache references to each.
    chunks: CacheMap<usize, usize>,
}

impl AdmissionFootprint {
    fn charge_chunk(&mut self, ptr: usize) -> bool {
        if let hashbrown::hash_map::Entry::Vacant(entry) = self.chunks.entry(ptr) {
            entry.insert(0);
            true
        } else {
            false
        }
    }

    fn add_entry(&mut self, key_bytes: u64, table: &Arc<Table>) {
        self.entries += 1;
        self.bytes = self.bytes.saturating_add(key_bytes);
        if self.tables.insert(Arc::as_ptr(table) as usize) {
            self.bytes = self.bytes.saturating_add(table.own_bytes());
            for chunk in &table.chunks {
                if self.charge_chunk(Arc::as_ptr(chunk) as usize) {
                    self.bytes = self.bytes.saturating_add(chunk_bytes(chunk));
                }
            }
        }
    }
}

/// Minimum retained bytes for a single entry, excluding the key's string buffers.
fn standalone_table_bytes(table: &Table) -> u64 {
    let mut distinct_chunks = 0u64;
    let mut chunk_count = 0usize;
    if table.chunks.len() <= 8 {
        for (i, c) in table.chunks.iter().enumerate() {
            let ptr = Arc::as_ptr(c) as usize;
            if !table.chunks[..i]
                .iter()
                .any(|prev| Arc::as_ptr(prev) as usize == ptr)
            {
                distinct_chunks = distinct_chunks.saturating_add(chunk_bytes(c));
                chunk_count += 1;
            }
        }
    } else {
        let mut seen: FxHashSet<usize> = FxHashSet::default();
        for c in &table.chunks {
            if seen.insert(Arc::as_ptr(c) as usize) {
                distinct_chunks = distinct_chunks.saturating_add(chunk_bytes(c));
                chunk_count += 1;
            }
        }
    }
    let min_maps = min_map_bytes::<Key, Entry>(1)
        .saturating_add(min_map_bytes::<usize, SharedHold>(1))
        .saturating_add(min_map_bytes::<usize, SharedHold>(chunk_count));
    table
        .own_bytes()
        .saturating_add(distinct_chunks)
        .saturating_add(min_maps)
}

struct Cache {
    inner: Mutex<Inner>,
    capacity: AtomicU64,
    hits: AtomicU64,
    misses: AtomicU64,
    #[cfg(test)]
    before_insert_lock: Option<Arc<dyn Fn() + Send + Sync>>,
}

static CACHE: std::sync::LazyLock<Cache> =
    std::sync::LazyLock::new(|| Cache::new(DEFAULT_CAPACITY));

/// A coherent snapshot of the process-wide cache's retained-table accounting.
///
/// The estimate deduplicates shared `Arc<Table>` and `Chunk` allocations across cached
/// entries and accounts for fact-chunk `Vec` capacity (including spare capacity),
/// local-term key buffers and vector capacities, cache-key `String` capacities,
/// hash-table bucket capacities, and 16 bytes of allocator metadata per non-empty heap
/// allocation. It is neither exact allocator usage nor RSS, and excludes tables kept alive
/// only by a caller (which reduce the cache's eviction allowance until dropped).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CacheStats {
    pub capacity_bytes: u64,
    pub estimated_bytes: u64,
    pub tables: usize,
    /// Successful lookups since process start, including subsequently evicted entries.
    pub hits: u64,
    /// Unsuccessful lookups since process start, including while retention is disabled.
    pub misses: u64,
}

impl Cache {
    fn new(capacity: u64) -> Self {
        Self {
            inner: Mutex::new(Inner::default()),
            capacity: AtomicU64::new(capacity),
            hits: AtomicU64::new(0),
            misses: AtomicU64::new(0),
            #[cfg(test)]
            before_insert_lock: None,
        }
    }

    fn set_capacity(&self, bytes: u64) {
        let mut inner = self.inner.lock();
        self.capacity.store(bytes, Ordering::Relaxed);
        inner.prune_evicted_held();
        evict(&mut inner, bytes, None);
    }

    fn snapshot(&self) -> CacheStats {
        let mut inner = self.inner.lock();
        inner.prune_evicted_held();
        CacheStats {
            capacity_bytes: self.capacity.load(Ordering::Relaxed),
            estimated_bytes: inner.retained_bytes(),
            tables: inner.map.len(),
            hits: self.hits.load(Ordering::Relaxed),
            misses: self.misses.load(Ordering::Relaxed),
        }
    }

    #[cfg(test)]
    fn put(&self, key: Key, table: Arc<Table>) {
        self.put_with_owner(key, table, None);
    }

    fn put_with_owner(
        &self,
        key: Key,
        table: Arc<Table>,
        owner: Option<&sparkles_core::index::BlockCache>,
    ) {
        let table_bytes = standalone_table_bytes(&table);
        #[cfg(test)]
        if let Some(before_lock) = &self.before_insert_lock {
            before_lock();
        }
        let mut inner = self.inner.lock();
        // A shrink that completed while this insertion waited must win.
        let cap = self.capacity.load(Ordering::Relaxed);
        if cap == 0 || table_bytes > cap {
            return;
        }
        let replacement = inner.map.get(&key);
        let key_bytes = replacement.map_or_else(|| key.heap_bytes(), |entry| entry.key_bytes);
        let standalone = table_bytes.saturating_add(key_bytes);
        if standalone > cap {
            return;
        }
        let replacing = replacement.is_some();
        inner.prune_evicted_held();
        let fits_without_growth = !replacing
            && inner.map.len() < inner.map.capacity()
            && inner.tables.len() < inner.tables.capacity()
            && table.chunks.len() <= inner.chunks.capacity() - inner.chunks.len()
            && inner.total_bytes().saturating_add(standalone) <= cap;
        let fits_empty = inner.map.is_empty() && inner.caller_held_evicted_bytes() == 0;
        let victims = if fits_without_growth || fits_empty {
            Vec::new()
        } else if let Some(victims) = inner.admission_victims(&key, &table, cap) {
            victims
        } else {
            return;
        };
        // A table may share chunks with a different entry. Charge its
        // stand-alone estimate conservatively so either can outlive the other.
        if let Some(owner) = owner
            && table.lease.get().is_none()
        {
            match owner.reserve_retained(standalone) {
                Ok(Some(lease)) => {
                    let _ = table.lease.set(lease);
                }
                Ok(None) => {}
                Err(_) => return,
            }
        }
        inner.tick += 1;
        let used = inner.tick;
        if let Some(existing) = inner.map.get_mut(&key) {
            let old_table = std::mem::replace(&mut existing.table, table);
            let new_table = existing.table.clone();
            existing.used = used;
            inner.retain_table(&new_table);
            drop(new_table);
            inner.release_table(old_table);
        } else {
            inner.retain_table(&table);
            inner.key_bytes = inner.key_bytes.saturating_add(key_bytes);
            inner.map.insert(
                key,
                Entry {
                    table,
                    key_bytes,
                    used,
                },
            );
        }
        evict(&mut inner, cap, Some(victims));
    }

    #[cfg(test)]
    fn get(&self, key: &Key) -> Option<Arc<Table>> {
        let mut inner = self.inner.lock();
        inner.tick += 1;
        let tick = inner.tick;
        match inner.map.get_mut(key) {
            Some(e) => {
                e.used = tick;
                self.hits.fetch_add(1, Ordering::Relaxed);
                Some(e.table.clone())
            }
            None => {
                self.misses.fetch_add(1, Ordering::Relaxed);
                None
            }
        }
    }
}

/// Set the cache's capacity in bytes (0 turns it off and empties it).
pub fn set_capacity(bytes: u64) {
    CACHE.set_capacity(bytes);
    // no table outlives a disabled cache, so neither does an anchor and its delta
    if bytes == 0 {
        crate::reuse::clear();
    }
}

/// A secondary index is optional. Reserve at least half of the bounded
/// cache for compact results and schema tables as the working set grows.
pub(crate) fn overlay_fits(bytes: u64) -> bool {
    let stats = snapshot();
    stats.estimated_bytes.saturating_add(bytes) <= stats.capacity_bytes / 2
}

/// The cache's capacity in bytes.
pub fn capacity() -> u64 {
    CACHE.capacity.load(Ordering::Relaxed)
}

/// Statistics of the cache: (tables, bytes, hits, misses).
pub fn stats() -> (usize, u64, u64, u64) {
    let s = snapshot();
    (s.tables, s.estimated_bytes, s.hits, s.misses)
}

/// Capacity, retained estimates and lookup counters from one cache observation.
pub fn snapshot() -> CacheStats {
    CACHE.snapshot()
}

/// Empty the cache.
pub fn clear() {
    {
        let mut inner = CACHE.inner.lock();
        inner.clear_all();
    }
    crate::reuse::clear();
    crate::qlrewrite::clear();
}

fn evict(inner: &mut Inner, cap: u64, victims: Option<Vec<Reverse<Victim>>>) {
    if cap == 0 {
        inner.clear_all();
        return;
    }
    let mut pending = victims;
    let mut queue = None;
    loop {
        if inner.total_bytes() <= cap {
            if inner.map.is_empty() {
                inner.reset_maps();
            }
            return;
        }
        // Evicting a borrowed entry can grow its weak map. Recompute the minimum
        // for both sets of maps before deciding that another entry must go.
        if inner.map.is_empty()
            || inner
                .payload_bytes()
                .saturating_add(inner.min_map_overhead_bytes())
                .saturating_add(inner.evicted_tables.min_bytes())
                .saturating_add(inner.evicted_chunks.min_bytes())
                <= cap
        {
            break;
        }

        // A put already identified the unborrowed victims before changing ownership.
        // For a resize, classify once and use borrowed victims only as a last resort.
        let queue = queue.get_or_insert_with(|| {
            BinaryHeap::from(pending.take().unwrap_or_else(|| {
                inner
                    .map
                    .values()
                    .map(|entry| {
                        Reverse(Victim {
                            borrowed: inner.is_externally_held(&entry.table, None),
                            used: entry.used,
                        })
                    })
                    .collect()
            }))
        });
        let Some(Reverse(victim)) = queue.pop() else {
            break;
        };
        inner.remove_at_tick(victim.used);
    }
    inner.shrink_maps();
    inner.evicted_tables.shrink_to_fit();
    inner.evicted_chunks.shrink_to_fit();
    debug_assert!(inner.map.is_empty() || inner.total_bytes() <= cap);
}

pub(crate) fn get(key: &Key) -> Option<Arc<Table>> {
    let mut inner = CACHE.inner.lock();
    inner.tick += 1;
    let tick = inner.tick;
    match inner.map.get_mut(key) {
        Some(e) => {
            e.used = tick;
            CACHE.hits.fetch_add(1, Ordering::Relaxed);
            Some(e.table.clone())
        }
        None => {
            CACHE.misses.fetch_add(1, Ordering::Relaxed);
            None
        }
    }
}

pub(crate) fn put(key: Key, table: Arc<Table>, owner: &sparkles_core::index::BlockCache) {
    CACHE.put_with_owner(key, table, Some(owner));
}

/// Whether the cache holds a table for `key`, without counting a hit or a miss and
/// without marking the table used: the cost estimate of `auto` asks before a derivation
/// decides whether to read the table (spec F17 §4.3).
pub(crate) fn peek(key: &Key) -> bool {
    CACHE.inner.lock().map.contains_key(key)
}

#[cfg(test)]
#[path = "tables_tests.rs"]
mod tests;
