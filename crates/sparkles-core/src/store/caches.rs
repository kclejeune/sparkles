//! Caches that several stores share (spec X08 §3).
//!
//! A server or an embedding catalog builds one [`SharedCaches`] and gives each dataset a
//! [`CacheScope`] of it through [`StoreOptions::shared`](super::StoreOptions::shared).
//! The block, result and SERVICE caches are then sized once for the process and every
//! store reads through a view that counts its own hits, misses and bytes. The history
//! cache is a list of materialized states per store, so the stores share a
//! [`ByteBudget`] instead.

use crate::index::SharedBlocks;
use crate::sparql::cache::ResultStore;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};

/// Shared by the cache and its views, including read-through snapshots.
/// The first owner fixes the domain. Work-only pools retain their existing
/// independent cache policy.
#[derive(Clone, Debug, Default)]
pub(crate) struct Retained(Arc<std::sync::OnceLock<sparkles_budget::ParentHandle>>);

impl Retained {
    pub(crate) fn bind(&self, pool: &Arc<crate::sparql::pool::QueryPool>) {
        if pool.tracks_retained() {
            self.0.get_or_init(|| pool.retained_parent());
        }
    }

    pub(crate) fn bound(&self) -> bool {
        self.0.get().is_some()
    }

    pub(crate) fn reserve(
        &self,
        bytes: u64,
    ) -> crate::Result<Option<sparkles_budget::MemoryLease>> {
        self.0
            .get()
            .map(|p| p.reserve(bytes))
            .transpose()
            .map_err(Self::refused)
    }

    fn refused(e: sparkles_budget::ParentRefused) -> crate::Error {
        let (limit, requested) = match e {
            sparkles_budget::ParentRefused::Limit {
                limit, requested, ..
            } => (limit, requested),
            _ => (0, u64::MAX),
        };
        crate::Error::BudgetExceeded(crate::Budget {
            kind: crate::BudgetKind::ServerMemory,
            limit,
            requested,
        })
    }

    pub(crate) fn resize(
        &self,
        lease: &mut Option<sparkles_budget::MemoryLease>,
        bytes: u64,
    ) -> crate::Result<()> {
        if let Some(l) = lease {
            if bytes > l.bytes() {
                l.try_grow(bytes - l.bytes()).map_err(Self::refused)?;
            } else if bytes < l.bytes() {
                l.shrink(l.bytes() - bytes).map_err(Self::refused)?;
            }
        } else {
            *lease = self.reserve(bytes)?;
        }
        Ok(())
    }
}

/// A byte total with a capacity that several owners charge. The budget does not evict
/// anything. An owner that finds it over capacity gives back its own bytes.
#[derive(Debug)]
pub struct ByteBudget {
    pub(crate) retained: Retained,
    capacity: AtomicU64,
    used: AtomicU64,
}

impl ByteBudget {
    pub fn new(capacity: u64) -> ByteBudget {
        ByteBudget {
            retained: Default::default(),
            capacity: AtomicU64::new(capacity),
            used: AtomicU64::new(0),
        }
    }
    pub fn capacity(&self) -> u64 {
        self.capacity.load(Ordering::Relaxed)
    }
    pub fn used(&self) -> u64 {
        self.used.load(Ordering::Relaxed)
    }
    pub fn over(&self) -> bool {
        self.used() > self.capacity()
    }
    /// Move the charge of one owner from `from` to `to` bytes.
    pub(crate) fn settle(&self, from: u64, to: u64) {
        if to >= from {
            self.used.fetch_add(to - from, Ordering::Relaxed);
        } else {
            self.used.fetch_sub(from - to, Ordering::Relaxed);
        }
    }
}

/// A shared charge against a [`ByteBudget`] that stays accounted until the
/// last owner holding it drops (for example, both a history cache entry and
/// any snapshot or derived triple-masked snapshot that shares its delta nodes).
#[derive(Debug)]
pub(crate) struct BudgetHold {
    budget: Arc<ByteBudget>,
    _lease: Option<sparkles_budget::MemoryLease>,
    bytes: u64,
}

impl BudgetHold {
    pub(crate) fn new(budget: Arc<ByteBudget>, bytes: u64) -> Option<Arc<Self>> {
        let lease = budget.retained.reserve(bytes).ok()?;
        budget.settle(0, bytes);
        Some(Arc::new(Self {
            budget,
            bytes,
            _lease: lease,
        }))
    }
}

impl Drop for BudgetHold {
    fn drop(&mut self) {
        self.budget.settle(self.bytes, 0);
    }
}

/// The sizes of the caches a server shares, in bytes. 0 disables the result and SERVICE
/// caches.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CacheSizes {
    pub blocks: u64,
    pub results: u64,
    pub service: u64,
    pub history: u64,
}

impl Default for CacheSizes {
    /// The default memory profile (spec X08 §3.3).
    fn default() -> Self {
        CacheSizes {
            blocks: 1 << 30,
            results: 256 << 20,
            service: 64 << 20,
            history: 512 << 20,
        }
    }
}

impl CacheSizes {
    /// The `small` memory profile, for constrained hosts.
    pub fn small() -> CacheSizes {
        CacheSizes {
            blocks: 256 << 20,
            results: 64 << 20,
            service: 16 << 20,
            history: 128 << 20,
        }
    }

    /// Cache sizes scaled to `capacity` (physical or cgroup RAM in bytes), capped at the
    /// default large-host profile (`1856 MiB` total). Keeps the 4 core caches within one
    /// quarter of available capacity so embedded stores do not OOM small containers.
    pub fn for_capacity(capacity: Option<u64>) -> CacheSizes {
        const FALLBACK_CAPACITY: u64 = 512 << 20;
        const MIB: u64 = 1 << 20;
        let full = CacheSizes::default();
        let total = full.blocks + full.results + full.service + full.history;
        let budget = capacity.unwrap_or(FALLBACK_CAPACITY) / 4;
        if budget >= total {
            return full;
        }
        let scale = |tier: u64| {
            let bytes = (u128::from(tier) * u128::from(budget) / u128::from(total)) as u64;
            if bytes >= MIB {
                bytes / MIB * MIB
            } else {
                bytes
            }
        };
        CacheSizes {
            blocks: scale(full.blocks),
            results: scale(full.results),
            service: scale(full.service),
            history: scale(full.history),
        }
    }

    /// Cache sizes scaled to the current host or cgroup memory capacity.
    pub fn for_host() -> CacheSizes {
        Self::for_capacity(crate::builder::memory::capacity())
    }
}

struct Inner {
    sizes: CacheSizes,
    blocks: SharedBlocks,
    results: Arc<ResultStore>,
    history: Arc<ByteBudget>,
    next_ns: AtomicU32,
}

/// The block, result, SERVICE and history caches of a whole server or catalog.
#[derive(Clone)]
pub struct SharedCaches {
    inner: Arc<Inner>,
}

impl std::fmt::Debug for SharedCaches {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SharedCaches")
            .field("sizes", &self.inner.sizes)
            .finish()
    }
}

impl SharedCaches {
    pub fn new(sizes: CacheSizes) -> SharedCaches {
        SharedCaches {
            inner: Arc::new(Inner {
                sizes,
                blocks: SharedBlocks::new(sizes.blocks),
                results: Arc::new(ResultStore::new(sizes.results, sizes.service)),
                history: Arc::new(ByteBudget::new(sizes.history)),
                next_ns: AtomicU32::new(1),
            }),
        }
    }

    #[doc(hidden)]
    pub fn bind_pool(&self, pool: &Arc<crate::sparql::pool::QueryPool>) {
        self.blocks().retained.bind(pool);
        self.results().retained.bind(pool);
        self.results().service().retained.bind(pool);
        self.history().retained.bind(pool);
    }

    pub fn sizes(&self) -> CacheSizes {
        self.inner.sizes
    }
    pub fn blocks(&self) -> &SharedBlocks {
        &self.inner.blocks
    }
    pub fn results(&self) -> &Arc<ResultStore> {
        &self.inner.results
    }
    pub fn history(&self) -> &Arc<ByteBudget> {
        &self.inner.history
    }

    /// A scope with a namespace of its own, for one dataset and its branches.
    pub fn scope(&self) -> CacheScope {
        // the block cache keeps 24 bits of namespace, so the numbers wrap after 16M
        // datasets opened by one process, which only blurs the accounting of old ones
        let ns = self.inner.next_ns.fetch_add(1, Ordering::Relaxed) & 0xff_ffff;
        CacheScope {
            caches: self.clone(),
            ns: ns.max(1),
        }
    }
}

/// A dataset's share of [`SharedCaches`]: the caches and the namespace its entries use.
#[derive(Clone, Debug)]
pub struct CacheScope {
    pub caches: SharedCaches,
    pub ns: u32,
}

impl CacheScope {
    pub(crate) fn block_cache(&self) -> Arc<crate::index::BlockCache> {
        Arc::new(crate::index::BlockCache::attach(
            self.caches.blocks(),
            self.ns,
        ))
    }
    pub(crate) fn result_cache(&self, min_ms: f64) -> Arc<crate::sparql::cache::ResultCache> {
        Arc::new(crate::sparql::cache::ResultCache::attach(
            self.caches.results(),
            self.ns,
            min_ms,
        ))
    }
}

#[cfg(test)]
mod retained_tests {
    use super::*;
    use crate::sparql::pool::QueryPool;

    #[test]
    fn retained_history_obeys_explicit_zero_and_releases_with_last_pin() {
        for capacity in [0, 64] {
            let pool = QueryPool::with_retained_capacity(4096, capacity).unwrap();
            let caches = SharedCaches::new(CacheSizes::small());
            caches.bind_pool(&pool);
            let budget = caches.history();
            assert!(BudgetHold::new(budget.clone(), capacity + 1).is_none());
            assert_eq!(budget.used(), 0);
            let hold = BudgetHold::new(budget.clone(), capacity).unwrap();
            let pin = hold.clone();
            drop(hold);
            assert_eq!(pool.domain_stats().retained_reserved, capacity);
            assert!(BudgetHold::new(budget.clone(), 1).is_none());
            drop(pin);
            assert_eq!(budget.used(), 0);
            assert_eq!(pool.domain_stats().retained_reserved, 0);
        }
    }

    #[test]
    fn host_scaled_cache_and_store_options_respect_small_hosts_and_overrides() {
        let small = CacheSizes::for_capacity(Some(512 << 20));
        let small_total = small.blocks + small.results + small.service + small.history;
        assert!(small_total <= (128 << 20), "{small:?}");
        assert!(small.blocks > 0 && small.history > 0);

        let large = CacheSizes::for_capacity(Some(16 << 30));
        assert_eq!(large, CacheSizes::default());

        let unknown = CacheSizes::for_capacity(None);
        assert_eq!(unknown, small);

        let opts = crate::store::StoreOptions::for_capacity(Some(512 << 20));
        assert_eq!(opts.cache_bytes, small.blocks);
        assert_eq!(opts.geo_budget_bytes, 256 << 20);

        let overridden = opts
            .with_cache_bytes(42 << 20)
            .with_geo_budget_bytes(99 << 20);
        assert_eq!(overridden.cache_bytes, 42 << 20);
        assert_eq!(overridden.geo_budget_bytes, 99 << 20);

        let large_opts = crate::store::StoreOptions::for_capacity(Some(32 << 30));
        assert_eq!(large_opts.cache_bytes, 1 << 30);
        assert_eq!(large_opts.geo_budget_bytes, 4 << 30);
    }
}
