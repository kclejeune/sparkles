use crate::budget::*;
use crate::circuit::Circuit;
use crate::compile::compile;
use crate::runtime::DeferredDrops;
use parking_lot::Mutex;
use sparkles_budget::{MemoryDomain, ParentRefused, Scope};
use sparkles_core::Result;
use sparkles_core::sparql::parse_query;
use sparkles_core::sparql::pool::QueryPool;
use sparkles_core::store::{Store, StoreOptions};
use sparkles_core::task::Control;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

/// Proves that `Circuit` frees its snapshot/payloads strictly before its
/// `ViewBudget` returns credit to the parent, and that `DeferredDrops` drops
/// detached circuits strictly before detached retired leases on both normal exit
/// and early-`?` error paths.
#[test]
fn circuit_and_deferred_drops_free_payloads_before_parent_release() {
    let store = Store::in_memory(StoreOptions::default());
    sparkles_core::sparql::update::update(
        &store,
        "INSERT DATA { <urn:a> <urn:p> \"hello\" . <urn:b> <urn:p> \"world\" }",
        &sparkles_core::sparql::QueryOptions::default(),
    )
    .unwrap();
    let snap = store.snapshot();
    // Advance the store past `snap` so `circuit` is the sole owner of `snap`.
    sparkles_core::sparql::update::update(
        &store,
        "INSERT DATA { <urn:b> <urn:p> \"2\" }",
        &sparkles_core::sparql::QueryOptions::default(),
    )
    .unwrap();
    let weak_snap = Arc::downgrade(&snap);

    let domain = MemoryDomain::unpooled();
    let release_saw_dead_snap = Arc::new(AtomicBool::new(false));
    let release_count = Arc::new(AtomicUsize::new(0));
    let check_snap = weak_snap.clone();
    let flag = release_saw_dead_snap.clone();
    let count = release_count.clone();
    let parent = domain.parent(
        |_| Ok(()),
        move |bytes| {
            if bytes > 0 {
                count.fetch_add(1, Ordering::SeqCst);
                // When the circuit drops, its `snap` field must already have dropped
                // before `budget` returns credit to the parent.
                if check_snap.strong_count() == 0 {
                    flag.store(true, Ordering::SeqCst);
                }
            }
        },
    );

    let q = parse_query("SELECT ?s ?o WHERE { ?s <urn:p> ?o }", None, &[]).unwrap();
    let mut circuit = Circuit::new(compile(&q, None).unwrap(), None);
    circuit.set_pool(None, Some(parent.clone()));
    circuit.build(snap, &Control::none()).unwrap();
    // `circuit.snap` and its published `circuit.version.snap` both own `snap` and must
    // drop strictly before `circuit.budget` returns credit to `parent`.
    assert_eq!(weak_snap.strong_count(), 2);
    drop(circuit);
    assert!(
        release_count.load(Ordering::SeqCst) >= 1,
        "dropping charged circuit must release parent credit"
    );
    assert!(
        release_saw_dead_snap.load(Ordering::SeqCst),
        "circuit payloads (snap) must drop strictly before parent release callback runs"
    );

    // Now verify `DeferredDrops` drop order on an early `?` error exit:
    // detached circuit payloads must drop before detached retired leases.
    let snap2 = store.snapshot();
    drop(store);
    let weak_snap2 = Arc::downgrade(&snap2);
    let err_flag = Arc::new(AtomicBool::new(false));
    let err_count = Arc::new(AtomicUsize::new(0));
    let check_snap2 = weak_snap2.clone();
    let flag2 = err_flag.clone();
    let count2 = err_count.clone();
    let parent2 = domain.parent(
        |_| Ok(()),
        move |bytes| {
            if bytes > 0 {
                count2.fetch_add(1, Ordering::SeqCst);
                assert_eq!(
                    check_snap2.strong_count(),
                    0,
                    "detached circuit payload must drop strictly before retired lease releases credit"
                );
                flag2.store(true, Ordering::SeqCst);
            }
        },
    );

    let mut taken_budget = None;
    let early_err = || -> Result<()> {
        let mut deferred = DeferredDrops::default();
        let mut old = Circuit::new(compile(&q, None).unwrap(), None);
        old.set_pool(None, Some(parent2.clone()));
        old.build(snap2, &Control::none())?;
        let lease = parent2.reserve(4096).unwrap();
        let (_, b) = old.take_budget();
        // Simulate transferring the budget onto the live replacement circuit while
        // `old` and `lease` are queued in `DeferredDrops`.
        taken_budget = Some(b);
        deferred.retired.push(lease);
        deferred.circuits.push(old);
        // Simulate an early `?` return (e.g. `reg.view(name)?` after `sync_inference`).
        Err(sparkles_core::error::Error::NotFound("simulated".into()))
    };
    assert!(early_err().is_err());
    assert!(err_flag.load(Ordering::SeqCst));
    assert!(err_count.load(Ordering::SeqCst) >= 1);
    drop(taken_budget);
}

#[test]
fn operator_state_returns_active_and_retired_chunks_on_unwind() {
    use sparkles_budget::{LIVE_SLACK, LIVE_STEP};

    struct Interrupted;

    let pool = QueryPool::new(4 * LIVE_SLACK);
    let parent = pool.work_parent();
    let sibling = parent.reserve(17).unwrap();
    let panic = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let budget = ViewBudget::new(None, Some(parent));
        budget.try_set_state(LIVE_STEP - 1).unwrap();
        assert_eq!(pool.granted(), sibling.bytes() + LIVE_STEP);
        budget.try_set_state(LIVE_STEP).unwrap();
        assert_eq!(pool.granted(), sibling.bytes() + LIVE_STEP);
        budget.try_set_state(LIVE_STEP + 1).unwrap();
        assert_eq!(pool.granted(), sibling.bytes() + 2 * LIVE_STEP);

        budget.try_set_state(2 * LIVE_SLACK + 1).unwrap();
        let peak = sibling.bytes() + 2 * LIVE_SLACK + LIVE_STEP;
        assert_eq!(pool.granted(), peak);
        budget.try_set_state(1).unwrap();
        assert_eq!(pool.granted(), peak);
        drop(budget.drain_retired());
        assert!(pool.granted() < peak);
        assert!(pool.granted() > sibling.bytes());
        // The next reduction leaves both active and retired credit to unwind.
        budget.try_set_state(2 * LIVE_SLACK + 1).unwrap();
        budget.try_set_state(LIVE_STEP + 1).unwrap();
        assert_eq!(pool.granted(), peak);
        std::panic::panic_any(Interrupted);
    }))
    .unwrap_err();
    assert!(panic.is::<Interrupted>());
    assert_eq!(pool.granted(), sibling.bytes());
    drop(sibling);
    assert_eq!(pool.granted(), 0);
}

/// Proves that `local_limit` is enforced without a 64 KiB `LIVE_STEP` slack overshoot
/// when a nested child reserves alongside operator pass bytes.
#[test]
fn local_limit_enforces_child_bytes_without_live_step_overshoot() {
    let budget = ViewBudget::new(
        Some(32 << 10),
        Some(MemoryDomain::unpooled().parent(|_| Ok(()), |_| {})),
    );
    let handle = budget.handle();
    handle.try_reserve_pass(24 << 10).unwrap();
    let (child, _grant) = handle.child_parent(None).unwrap().unwrap();
    // Remaining local room is 8 KiB; requesting 16 KiB from the child must fail
    // rather than being masked by subtracting LIVE_STEP (64 KiB).
    let err = child.reserve(16 << 10).unwrap_err();
    assert!(
        matches!(
            err,
            ParentRefused::Limit {
                scope: Scope::Local,
                ..
            }
        ),
        "expected Scope::Local refusal without 64 KiB overshoot, got {err:?}"
    );
    // Exact remaining 8 KiB still succeeds.
    let ok = child.reserve(8 << 10).unwrap();
    drop(ok);
    handle.release_pass(24 << 10);
}

/// Proves that dropping a `Slot` with populated `Slot::history` (and its active
/// `history_reclaim_hook`) frees `HistoryBuf` strictly before `ViewBudget`'s
/// `LiveCredit` and `retired` leases return credit to the parent.
#[test]
fn slot_drop_frees_history_buf_before_parent_release() {
    use crate::runtime::{Runtime, RuntimeOptions};
    use crate::views::ViewDef;
    use sparkles_core::sparql::pool::QueryPool;

    let store = Store::in_memory(StoreOptions::default());
    sparkles_core::sparql::update::update(
        &store,
        "INSERT DATA { <urn:a> <urn:p> \"seed\" }",
        &sparkles_core::sparql::QueryOptions::default(),
    )
    .unwrap();

    let history_dead_on_release = Arc::new(AtomicBool::new(false));
    let release_seen = Arc::new(AtomicUsize::new(0));

    // Build a Circuit + HistoryBuf pair wired exactly like `Runtime::cell_for`,
    // with a custom parent release callback that checks `HistoryBuf`'s strong count.
    let domain = MemoryDomain::unpooled();
    let hist = Arc::new(Mutex::new(Vec::<Vec<Option<oxrdf::Term>>>::new()));
    let weak = Arc::downgrade(&hist);
    let dead_flag = history_dead_on_release.clone();
    let rel_count = release_seen.clone();
    let parent = domain.parent(
        |_| Ok(()),
        move |bytes| {
            if bytes > 0 {
                rel_count.fetch_add(1, Ordering::SeqCst);
                assert_eq!(
                    weak.strong_count(),
                    0,
                    "HistoryBuf must drop strictly before parent release callback runs"
                );
                dead_flag.store(true, Ordering::SeqCst);
            }
        },
    );

    struct MockSlot {
        _history: Arc<Mutex<Vec<Vec<Option<oxrdf::Term>>>>>,
        _circuit: Circuit,
    }

    let q = parse_query("SELECT ?s ?o WHERE { ?s <urn:p> ?o }", None, &[]).unwrap();
    let mut circuit = Circuit::new(compile(&q, None).unwrap(), None);
    circuit.set_pool(None, Some(parent));
    let hook_weak = Arc::downgrade(&hist);
    circuit.set_reclaim_external(Some(Arc::new(move |_| {
        let Some(h) = hook_weak.upgrade() else {
            return 0;
        };
        h.lock().clear();
        0
    })));
    circuit.build(store.snapshot(), &Control::none()).unwrap();
    hist.lock().push(vec![Some(oxrdf::Term::from(
        oxrdf::Literal::new_simple_literal("payload"),
    ))]);
    circuit.try_set_external(4096).unwrap();

    let slot = MockSlot {
        _history: hist,
        _circuit: circuit,
    };
    drop(slot);
    assert!(release_seen.load(Ordering::SeqCst) >= 1);
    assert!(history_dead_on_release.load(Ordering::SeqCst));

    // Also verify dropping a pooled `Runtime` with a populated named view (and
    // non-empty `Slot::history`) without calling `close()` cleanly returns pool
    // credit to exact 0 without leaking `HistoryBuf` through `reclaim_external`.
    let pool = QueryPool::new(16 << 20);
    let rt = Runtime::open_with_pool(
        None,
        store.dataset_id(),
        RuntimeOptions::default(),
        Some(pool.clone()),
    );
    rt.set_host(Arc::new(crate::runtime::OpenHost));
    rt.put(
        &store,
        "v",
        ViewDef::table("SELECT ?s ?o WHERE { ?s <urn:p> ?o }"),
    )
    .unwrap();
    rt.round(&store);
    sparkles_core::sparql::update::update(
        &store,
        "INSERT DATA { <urn:b> <urn:p> \"diff-row\" }",
        &sparkles_core::sparql::QueryOptions::default(),
    )
    .unwrap();
    rt.round(&store);
    assert!(pool.granted() > 0);
    drop(rt);
    assert_eq!(
        pool.granted(),
        0,
        "dropping Runtime without close() must free Slot::history and return credit to 0"
    );
}

#[test]
fn live_paged_snapshot_returns_decoding_credit_between_reader_polls() {
    use crate::runtime::{Runtime, RuntimeOptions};
    let store = Store::in_memory(StoreOptions::default());
    let rows: String = (0..8)
        .map(|i| format!(r#"<urn:s{i}> <urn:p> "{}-{i}" . "#, "w".repeat(100_000)))
        .collect();
    sparkles_core::sparql::update::update(
        &store,
        &format!("INSERT DATA {{ {rows} }}"),
        &Default::default(),
    )
    .unwrap();
    let pool = QueryPool::new(32 << 20);
    let rt = Runtime::open_with_pool(
        None,
        store.dataset_id(),
        RuntimeOptions::default(),
        Some(pool.clone()),
    );
    rt.set_host(Arc::new(crate::runtime::OpenHost));
    let live = rt
        .subscribe(
            &store,
            "SELECT ?s ?o WHERE { ?s <urn:p> ?o } ORDER BY ?s LIMIT 8",
            None,
            &Default::default(),
            true,
        )
        .unwrap();
    let mut event = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap()
        .block_on(live.recv_leased())
        .unwrap();
    assert!(matches!(&event.event, crate::LiveEvent::Snapshot { rows, .. } if rows.is_empty()));
    let pinned = pool.granted();
    for i in 0..8 {
        let more = event
            .visit_page(1, |row| {
                assert_eq!(row.position, Some(i));
                assert!(pool.granted() > pinned);
                true
            })
            .unwrap();
        assert_eq!(more, Some(i != 7));
        assert_eq!(pool.granted(), pinned);
    }
    drop(event);
    drop(live);
    drop(rt);
    assert_eq!(pool.granted(), 0);
}
