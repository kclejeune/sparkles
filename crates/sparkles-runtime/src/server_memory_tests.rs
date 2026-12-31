use super::*;

#[test]
fn default_caches_shrink_on_small_hosts_only() {
    let flags = CacheFlags::default();
    // plenty of memory: the built-in sizes
    assert_eq!(
        cache_sizes_for(&flags, Some(64 << 30)),
        CacheSizes::default()
    );
    assert_eq!(
        cache_sizes_for(&flags, None),
        cache_sizes_for(&flags, Some(FALLBACK_CAPACITY))
    );
    // a 4 GiB container: a quarter of it for the caches, in proportion
    let c = cache_sizes_for(&flags, Some(4 << 30));
    let total = c.blocks + c.results + c.service + c.history;
    assert!(total <= 1 << 30, "{c:?}");
    // 1,024 MiB of 2,112 MiB with the derived table cache, of 1,856 MiB without
    let blocks = if cfg!(feature = "reasoning") {
        496
    } else {
        564
    };
    assert_eq!(c.blocks, blocks << 20, "{c:?}");
    assert!(c.blocks < CacheSizes::default().blocks && c.blocks > CacheSizes::small().blocks);
    // Explicit overrides retain their sizes even beyond the automatic share.
    let flagged = CacheFlags {
        cache_mb: Some(2048),
        ..CacheFlags::default()
    };
    assert_eq!(cache_sizes_for(&flagged, Some(1 << 30)).blocks, 2048 << 20);
    let small = CacheFlags {
        memory_profile: Profile::Small,
        ..CacheFlags::default()
    };
    assert_eq!(cache_sizes_for(&small, Some(64 << 30)), CacheSizes::small());
}

/// An 8 GiB container fits the four store caches in its quarter. The derived table
/// cache, which only a build with reasoning has, tips them over.
#[test]
fn the_derived_table_cache_counts_only_where_it_is_built() {
    let c = cache_sizes_for(&CacheFlags::default(), Some(8 << 30));
    if cfg!(feature = "reasoning") {
        assert!(c.blocks < CacheSizes::default().blocks, "{c:?}");
    } else {
        assert_eq!(c, CacheSizes::default());
    }
}

#[test]
fn automatic_tiers_fit_the_remainder_on_small_and_unknown_hosts() {
    for memory_profile in [Profile::Default, Profile::Small] {
        for available in [None, Some(0), Some(64 * MIB), Some(512 * MIB)] {
            let capacity = available.unwrap_or(FALLBACK_CAPACITY);
            let flags = CacheFlags {
                memory_profile,
                ..Default::default()
            };
            let (cache, tables) = cache_plan(&flags, available);
            let total = configured_cache_bytes(&cache, tables);
            assert!(total <= capacity / 4);
            assert_eq!(
                pool_capacity_for_memory(capacity, &cache, tables),
                (capacity - total) / 2
            );
            let flags = CacheFlags {
                cache_mb: Some(128),
                ..flags
            };
            let (cache, tables) = cache_plan(&flags, available);
            assert_eq!(configured_cache_bytes(&cache, tables), 128 * MIB);
        }
    }
}

#[cfg(feature = "reasoning")]
#[test]
fn derived_table_cache_follows_the_profile() {
    let flags = CacheFlags::default();
    assert_eq!(
        derived_table_cache_bytes_for(&flags, Some(64 << 30)),
        256 << 20
    );
    assert_eq!(
        derived_table_cache_bytes_for(&flags, Some(256 << 20)),
        7 << 20
    );
    let small = CacheFlags {
        memory_profile: Profile::Small,
        ..CacheFlags::default()
    };
    assert_eq!(
        derived_table_cache_bytes_for(&small, Some(64 << 30)),
        64 << 20
    );
    let flagged = CacheFlags {
        memory_profile: Profile::Small,
        derived_table_cache_mb: Some(0),
        ..CacheFlags::default()
    };
    assert_eq!(derived_table_cache_bytes_for(&flagged, None), 0);
}

fn pooled_call_fixture() -> AppState {
    let options = sparkles::store::StoreOptions::default();
    let mut state = AppState::standalone(options.clone(), Duration::from_secs(30));
    let mut catalog = sparkles::catalog::CatalogOptions::from(options);
    catalog.memory.pool_bytes = Some(2 << 20);
    state.catalog = sparkles::Catalog::memory(catalog);
    state.limits.query_memory_bytes = Some(2 << 20);
    state
}

#[tokio::test]
async fn real_queued_call_cancellation_retires_its_ticket_without_an_admitted_grant() {
    use std::sync::atomic::AtomicBool;
    let state = pooled_call_fixture();
    let pool = state.catalog.pool().unwrap().clone();
    let held = pool.try_grant(2 << 20).unwrap();
    let flag = Arc::new(AtomicBool::new(false));
    let control = sparkles::task::Control::with_cancel(flag.clone());
    let mut waiting = Box::pin(acquire_for_call(&state, &control));
    assert!(futures_util::FutureExt::now_or_never(waiting.as_mut()).is_none());
    assert_eq!(pool.stats().waiting, 1);
    flag.store(true, Ordering::SeqCst);
    let result = tokio::time::timeout(Duration::from_secs(2), waiting)
        .await
        .unwrap();
    assert!(matches!(result, Err(sparkles::Error::Cancelled)));
    assert_eq!(pool.stats().waiting, 0);
    assert_eq!(pool.granted(), 2 << 20);
    drop(held);
    assert_eq!(pool.granted(), 0);
}

#[tokio::test]
async fn real_queued_call_absolute_deadline_precedes_server_admission_timeout() {
    let mut state = pooled_call_fixture();
    state.admission.wait = Duration::from_secs(10);
    let pool = state.catalog.pool().unwrap().clone();
    let held = pool.try_grant(2 << 20).unwrap();
    let mut control = sparkles::task::Control::none();
    control.deadline = Some(Instant::now() + Duration::from_millis(500));
    let mut waiting = Box::pin(acquire_for_call(&state, &control));
    assert!(futures_util::FutureExt::now_or_never(waiting.as_mut()).is_none());
    assert_eq!(pool.stats().waiting, 1);
    let result = tokio::time::timeout(Duration::from_secs(3), waiting)
        .await
        .unwrap();
    assert!(matches!(result, Err(sparkles::Error::Timeout)));
    assert_eq!(pool.stats().waiting, 0);
    assert_eq!(pool.granted(), 2 << 20);
    drop(held);
    assert_eq!(pool.granted(), 0);
}

#[tokio::test]
async fn call_admission_retains_the_original_typed_server_memory_refusal() {
    let mut state = pooled_call_fixture();
    state.admission.wait = Duration::ZERO;
    let pool = state.catalog.pool().unwrap().clone();
    let held = pool.try_grant(2 << 20).unwrap();
    let result = acquire_for_call(&state, &sparkles::task::Control::none()).await;
    assert!(
        matches!(result, Err(sparkles::Error::BudgetExceeded(ref budget))
            if budget.kind == sparkles::BudgetKind::ServerMemory && budget.limit == 2 << 20)
    );
    assert_eq!(pool.stats().waiting, 0);
    drop(held);
    assert_eq!(pool.granted(), 0);
}

#[test]
fn the_pool_size_comes_from_the_flag_then_the_profile_then_the_host() {
    let c = CacheSizes::default();
    assert_eq!(
        pool_capacity(Some(64), Profile::Default, &c, 0),
        Some(64 << 20)
    );
    assert_eq!(pool_capacity(Some(0), Profile::Small, &c, u64::MAX), None);
    assert_eq!(pool_capacity(None, Profile::Small, &c, u64::MAX), Some(0));
    assert_eq!(
        pool_capacity(Some(64), Profile::Default, &c, u64::MAX),
        Some(64 << 20)
    );
    if let Some(avail) = available_memory() {
        let got = pool_capacity(None, Profile::Default, &c, 0).unwrap();
        assert!(got <= avail / 2, "{got}");
    }
}

#[test]
fn host_pool_reserves_the_derived_cache_without_overflow_or_underflow() {
    let c = CacheSizes {
        blocks: 0,
        results: 0,
        service: 0,
        history: 0,
    };
    assert_eq!(pool_capacity_for_memory(2 << 30, &c, 512 << 20), 768 << 20);
    assert_eq!(pool_capacity_for_memory(2 << 30, &c, 0), 1 << 30);
    assert_eq!(pool_capacity_for_memory(64 << 20, &c, 128 << 20), 0);
    assert_eq!(
        pool_capacity_for_memory(u64::MAX, &CacheSizes::default(), u64::MAX),
        0
    );
}

#[test]
fn dynamic_memory_caps_scale_from_headroom_and_preserve_overrides() {
    // Unknown memory uses FALLBACK_CAPACITY (512 MiB).
    assert_eq!(
        default_vector_memory_mb_for(None),
        default_vector_memory_mb_for(Some(FALLBACK_CAPACITY))
    );
    assert_eq!(default_vector_memory_mb_for(Some(512 << 20)), 128);
    assert_eq!(default_geo_mb_for(Some(512 << 20)), 128);
    assert_eq!(default_max_mem_dataset_mb_for(Some(512 << 20)), 256);
    assert_eq!(default_pattern_memory_mb_for(Some(512 << 20)), 64);
    assert_eq!(default_format_memory_mb_for(Some(512 << 20)), 64);
    assert_eq!(default_algo_cache_mb_for(Some(512 << 20)), 32);
    assert_eq!(default_projection_keep_bytes_for(Some(512 << 20)), 64 << 20);
    assert_eq!(default_compaction_max_delta_mb_for(Some(512 << 20)), 64);

    // Large hosts reach the full upper caps.
    assert_eq!(default_vector_memory_mb_for(Some(32 << 30)), 4096);
    assert_eq!(default_geo_mb_for(Some(32 << 30)), 4096);
    assert_eq!(default_max_mem_dataset_mb_for(Some(32 << 30)), 4096);
    assert_eq!(default_pattern_memory_mb_for(Some(32 << 30)), 1024);
    assert_eq!(default_format_memory_mb_for(Some(32 << 30)), 512);
    assert_eq!(default_algo_cache_mb_for(Some(32 << 30)), 256);
    assert_eq!(
        default_projection_keep_bytes_for(Some(32 << 30)),
        crate::projection::KEEP_BYTES
    );

    // Per-query budget caps to the pool on small hosts and respects explicit 0 (unlimited).
    assert_eq!(
        query_memory_bytes_for(None, Profile::Default, Some(192 << 20), Some(512 << 20)),
        Some(192 << 20)
    );
    assert_eq!(
        query_memory_bytes_for(None, Profile::Default, Some(0), Some(512 << 20)),
        Some(MIB)
    );
    assert_eq!(
        query_memory_bytes_for(Some(0), Profile::Default, Some(192 << 20), Some(512 << 20)),
        None
    );
    assert_eq!(
        query_memory_bytes_for(None, Profile::Default, Some(16 << 30), Some(32 << 30)),
        Some(8192 << 20)
    );
    assert_eq!(
        query_memory_bytes_for(None, Profile::Small, Some(2048 << 20), Some(32 << 30)),
        Some(1024 << 20)
    );
}
