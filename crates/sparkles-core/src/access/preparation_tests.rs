use super::*;

#[test]
fn a_temporary_preparation_keeps_every_root_and_descendant_control() {
    let root_flag = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let composed = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let descendant = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let opts = crate::sparql::QueryOptions {
        cancellation: Some(crate::task::Cancellation::from_flags([composed.clone()])),
        ..Default::default()
    };
    let root = Preparation::for_query_controls(
        &opts,
        None,
        Some(root_flag.clone()),
        opts.cancellation.clone(),
    )
    .unwrap();
    let child = root
        .with_query_controls(Some(descendant.clone()), None, None)
        .unwrap();
    for flag in [&composed, &root_flag, &descendant] {
        let temporary = child.temporary_with_controls(4096).unwrap();
        temporary.check().unwrap();
        flag.store(true, Ordering::Relaxed);
        assert!(matches!(child.check(), Err(Error::Cancelled)));
        assert!(matches!(temporary.check(), Err(Error::Cancelled)));
        flag.store(false, Ordering::Relaxed);
    }
    let temporary = child.temporary_with_controls(4096).unwrap();
    assert_eq!(temporary.inner_used(), CONTEXT_BYTES);
    let before = child.inner_used();
    drop(temporary.reserve(1024).unwrap());
    assert_eq!(
        child.inner_used(),
        before,
        "a temporary has its own allowance"
    );
}

#[test]
fn neutral_work_stop_keeps_same_byte_parent_after_descendant_cancellation() {
    use sparkles_budget::WorkStopped;
    let root_flag = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let descendant = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let root = Preparation::new(Control::with_cancel(root_flag.clone()), 8192).unwrap();
    let child = root
        .checked_for_query(&crate::sparql::QueryOptions {
            cancel: Some(descendant.clone()),
            ..Default::default()
        })
        .unwrap();
    let parent = child.memory_parent().unwrap();
    let first = parent.reserve(4096).unwrap();
    descendant.store(true, Ordering::Relaxed);
    assert_eq!(child.check_work(), Err(WorkStopped::Cancelled));
    assert!(matches!(child.check(), Err(Error::Cancelled)));
    assert!(matches!(child.reserve(1), Err(Error::Cancelled)));
    // Byte-only finalization does not resume work or create a fresh root.
    let finalization = parent.reserve(1024).unwrap();
    assert_eq!(child.check_work(), Err(WorkStopped::Cancelled));
    assert!(parent.reserve(4096).is_err());
    assert_eq!(root.inner_used(), 256 + PARENT_BYTES + 4096 + 1024);
    drop(finalization);
    drop(first);
    drop(parent);
    assert_eq!(root.inner_used(), 256);
    root_flag.store(true, Ordering::Relaxed);
    assert_eq!(child.check_work(), Err(WorkStopped::Cancelled));
}

#[test]
fn request_receiver_checked_views_reuse_real_parent_and_one_aggregate_allowance() {
    use crate::sparql::{QueryOptions, output::NativeBudget, pool::QueryPool};
    let pool = QueryPool::new(4 << 20);
    let grant = Arc::new(pool.empty_grant());
    let opts = QueryOptions {
        grant: Some(grant.clone()),
        max_memory_bytes: Some(128 << 10),
        deadline: Some(std::time::Instant::now() + Duration::from_secs(60)),
        ..Default::default()
    };
    let root = Preparation::for_request(&opts).unwrap();
    let child = root.checked_for_query(&opts).unwrap();
    let same = child.checked_for_query(&opts).unwrap();
    assert!(root.inner.same(&child.inner));
    assert!(child.inner.same(&same.inner));
    assert_eq!(grant.used(), root.inner_used());
    assert!(root.inner_used() < 1024);
    let first = NativeBudget::from_preparation(&child)
        .unwrap()
        .text(&"x".repeat(64 << 10))
        .unwrap();
    let used = grant.used();
    assert!(
        matches!(NativeBudget::from_preparation(&same).unwrap().text(&"y".repeat(64 << 10)),
            Err(Error::BudgetExceeded(b)) if b.kind == BudgetKind::Memory && b.limit == 128 << 10)
    );
    assert_eq!(grant.used(), used);
    drop(root);
    drop(child);
    drop(same);
    assert!(grant.used() >= first.len() as u64);
    assert_eq!(first.len(), 64 << 10);
    drop(first);
    assert_eq!(grant.used(), 0);
    drop(opts);
    drop(grant);
    assert_eq!(pool.granted(), 0);
}

#[test]
fn checked_preparation_preserves_original_and_child_control_identity_without_replacement() {
    use crate::sparql::{QueryOptions, pool::QueryPool};
    use std::sync::atomic::AtomicBool;
    for stopped in 0..4 {
        let flags: [Arc<AtomicBool>; 4] = std::array::from_fn(|_| Arc::new(AtomicBool::new(false)));
        let opts = QueryOptions {
            cancel: Some(flags[0].clone()),
            cancellation: Some(crate::task::Cancellation::from_flags([flags[1].clone()])),
            deadline: Some(std::time::Instant::now() + Duration::from_secs(60)),
            max_memory_bytes: Some(1 << 20),
            ..Default::default()
        };
        let root = Preparation::for_request(&opts).unwrap();
        let mut child_opts = opts.clone();
        child_opts.cancel = Some(flags[2].clone());
        child_opts.cancellation = Some(crate::task::Cancellation::from_flags([flags[3].clone()]));
        let child = root.checked_for_query(&child_opts).unwrap();
        assert!(child.checked_for_query(&child_opts).is_ok());
        let mut changed = child_opts.clone();
        changed.cancel = Some(Arc::new(AtomicBool::new(false)));
        assert!(matches!(
            child.checked_for_query(&changed),
            Err(Error::Invalid(_))
        ));
        changed = child_opts.clone();
        // Equal current flag values or an equivalent-looking composition are
        // not proof that this is the same original cancellation source.
        changed.cancellation = Some(crate::task::Cancellation::from_flags([flags[3].clone()]));
        assert!(matches!(
            child.checked_for_query(&changed),
            Err(Error::Invalid(_))
        ));
        flags[stopped].store(true, Ordering::SeqCst);
        assert!(matches!(child.check(), Err(Error::Cancelled)));
    }
    let pool = QueryPool::new(4 << 20);
    let grant = Arc::new(pool.empty_grant());
    let root_opts = QueryOptions {
        grant: Some(grant.clone()),
        max_memory_bytes: Some(1 << 20),
        ..Default::default()
    };
    let root = Preparation::for_request(&root_opts).unwrap();
    let before = grant.used();
    let foreign = Arc::new(pool.empty_grant());
    let mut wrong = root_opts.clone();
    wrong.grant = Some(foreign.clone());
    assert!(
        matches!(root.checked_for_query(&wrong), Err(Error::Component(e)) if e.code == "foreign-grant")
    );
    assert_eq!(grant.used(), before);
    assert_eq!(foreign.used(), 0);
    wrong.cancel = Some(Arc::new(AtomicBool::new(true)));
    assert!(matches!(
        root.checked_for_query(&wrong),
        Err(Error::Cancelled)
    ));
    assert_eq!(grant.used(), before);
    assert_eq!(foreign.used(), 0);
    let mut relative = root_opts.clone();
    relative.timeout = Some(Duration::from_secs(1));
    assert!(matches!(
        root.checked_for_query(&relative),
        Err(Error::Invalid(_))
    ));
    assert_eq!(grant.used(), before);
    drop(root);
    assert_eq!(grant.used(), 0);
}

#[test]
fn checked_preparation_absolute_deadline_and_no_wait_apply_before_view_work() {
    use crate::sparql::QueryOptions;
    let root = Preparation::for_request(&QueryOptions {
        max_memory_bytes: Some(1 << 20),
        ..Default::default()
    })
    .unwrap()
    .with_no_wait(true);
    let end = std::time::Instant::now() + Duration::from_secs(60);
    let opts = QueryOptions {
        deadline: Some(end),
        ..Default::default()
    };
    let child = root.checked_for_query(&opts).unwrap();
    assert_eq!(child.query.as_ref().unwrap().deadline, Some(end));
    let lock = Mutex::new(());
    let held = lock.lock();
    assert!(matches!(child.lock(&lock), Err(Error::Invalid(_))));
    drop(held);
    let expired = QueryOptions {
        deadline: Some(std::time::Instant::now() - Duration::from_secs(1)),
        ..Default::default()
    };
    assert!(matches!(
        root.checked_for_query(&expired),
        Err(Error::Timeout)
    ));
    let before = root.inner_used();
    assert!(matches!(
        child.checked_for_query(&expired),
        Err(Error::Timeout)
    ));
    assert_eq!(root.inner_used(), before);
}

#[test]
fn checked_source_parent_release_wakes_outside_preparation_and_grant_locks() {
    use crate::sparql::pool::QueryPool;
    use std::sync::atomic::AtomicUsize;
    let pool = QueryPool::new(64 << 20);
    let grant = Arc::new(pool.empty_grant());
    let preparation = Preparation::with_grant(Control::none(), 128 << 20, grant.clone()).unwrap();
    let parent = preparation.memory_parent().unwrap();
    let held = parent.reserve(48 << 20).unwrap();
    let calls = Arc::new(AtomicUsize::new(0));
    let observed = calls.clone();
    let reentry = parent.clone();
    let waiter = pool.enter(
        32 << 20,
        Some(Arc::new(move || {
            drop(reentry.clone().reserve(1).unwrap());
            observed.fetch_add(1, Ordering::SeqCst);
        })),
    );
    drop(held);
    assert!(calls.load(Ordering::SeqCst) > 0);
    assert_eq!(preparation.inner_used(), CONTEXT_BYTES + PARENT_BYTES);
    drop(waiter);
    drop(parent);
    drop(preparation);
    assert_eq!(grant.used(), 0);
    drop(grant);
    assert_eq!(pool.granted(), 0);
}

#[test]
fn checked_source_parent_shares_original_local_and_pool_ownership() {
    use crate::sparql::pool::QueryPool;
    let pool = QueryPool::new(64 << 20);
    let grant = Arc::new(pool.empty_grant());
    let preparation = Preparation::with_grant(Control::none(), 4096, grant.clone()).unwrap();
    assert_eq!(grant.used(), CONTEXT_BYTES);
    let source = preparation.reserve(1024).unwrap();
    let parent = preparation.memory_parent().unwrap();
    assert_eq!(parent.domain(), pool.domain());
    let baseline = preparation.inner_used();
    let output = parent.reserve(4096 - baseline).unwrap();
    assert_eq!((preparation.inner_used(), grant.used()), (4096, 4096));
    assert!(matches!(
        parent.reserve(1),
        Err(sparkles_budget::ParentRefused::Limit {
            scope: sparkles_budget::Scope::Local,
            requested: 4097,
            ..
        })
    ));
    drop(source);
    assert_eq!((preparation.inner_used(), grant.used()), (3072, 3072));
    drop(output);
    drop(parent);
    assert_eq!(
        (preparation.inner_used(), grant.used()),
        (CONTEXT_BYTES, CONTEXT_BYTES)
    );
    drop(preparation);
    assert_eq!(grant.used(), 0);
    drop(grant);
    assert_eq!(pool.granted(), 0);
}

#[test]
fn checked_source_parent_refusal_rolls_back_without_changing_source_credit() {
    use crate::sparql::pool::QueryPool;
    let pool = QueryPool::new(64 << 20);
    let grant = Arc::new(pool.empty_grant());
    let preparation = Preparation::with_grant(Control::none(), u64::MAX, grant.clone()).unwrap();
    let parent = preparation.memory_parent().unwrap();
    let source = preparation.reserve(1024).unwrap();
    let baseline = (preparation.inner_used(), grant.used());
    assert!(matches!(
        parent.reserve(64 << 20),
        Err(sparkles_budget::ParentRefused::Limit {
            scope: sparkles_budget::Scope::Work,
            ..
        })
    ));
    assert_eq!((preparation.inner_used(), grant.used()), baseline);
    assert!(matches!(
        parent.reserve(u64::MAX),
        Err(sparkles_budget::ParentRefused::Overflow)
    ));
    assert_eq!((preparation.inner_used(), grant.used()), baseline);
    drop(source);
    drop(preparation);
    let credit = parent.reserve(17).unwrap();
    assert_eq!(grant.used(), CONTEXT_BYTES + PARENT_BYTES + 17);
    drop(credit);
    drop(parent);
    assert_eq!(grant.used(), 0);
}

#[test]
fn bound_read_source_keeps_real_prepared_backing_and_credit_until_last_clone() {
    let store = crate::store::Store::in_memory(Default::default());
    let snapshot = store.snapshot();
    let snapshot_owner = Arc::downgrade(&snapshot);
    let preparation = Preparation::new(Control::none(), 1 << 20).unwrap();
    let before = preparation.inner_used();
    let view = GraphAccess::all()
        .masked_controlled(&snapshot, &preparation)
        .unwrap();
    let backing = crate::sparql::checked_source_tests::AllocationWatch::new(
        view.inner.allocation_address(),
        &preparation,
    );
    let charged = preparation.inner_used();
    assert!(charged >= before + PreparedView::header_bytes().unwrap());
    let pressure = preparation.reserve(preparation.room()).unwrap();
    let source = view.read_source();
    let last = source.clone();
    drop(store);
    drop(snapshot);
    drop(view);
    drop(source);
    assert_eq!(backing.observed().1, 0);
    assert!(snapshot_owner.upgrade().is_some());
    assert!(matches!(
        preparation.reserve(1),
        Err(Error::BudgetExceeded(_))
    ));
    drop(pressure);
    assert_eq!(preparation.inner_used(), charged);
    drop(last);
    assert_eq!(backing.observed(), (charged, 1));
    assert!(snapshot_owner.upgrade().is_none());
    assert_eq!(preparation.inner_used(), before);
}

#[test]
fn prepared_backing_refuses_foreign_credit_and_cancellation_before_allocation() {
    let store = crate::store::Store::in_memory(Default::default());
    let snapshot = store.snapshot();
    drop(store);
    let access = Arc::new(GraphAccess::all());
    let expected = Preparation::new(Control::none(), 8192).unwrap();
    let foreign = Preparation::new(Control::none(), 8192).unwrap();
    let foreign_before = foreign.inner_used();
    let held = foreign
        .reserve(PreparedView::header_bytes().unwrap())
        .unwrap();
    assert!(PreparedView::new(access.clone(), snapshot.clone(), held, &expected).is_err());
    assert_eq!(foreign.inner_used(), foreign_before);
    assert_eq!(Arc::strong_count(&access), 1);
    assert_eq!(Arc::strong_count(&snapshot), 1);
    let control = Control::none();
    let cancelled = Preparation::new(control.clone(), 8192).unwrap();
    let before = cancelled.inner_used();
    let held = cancelled
        .reserve(PreparedView::header_bytes().unwrap())
        .unwrap();
    control.cancel.cancel();
    assert!(matches!(
        PreparedView::new(access.clone(), snapshot.clone(), held, &cancelled),
        Err(Error::Cancelled)
    ));
    assert_eq!(cancelled.inner_used(), before);
    assert_eq!(Arc::strong_count(&access), 1);
    assert_eq!(Arc::strong_count(&snapshot), 1);
}

#[test]
fn prepared_backing_is_admitted_before_policy_or_source_ownership() {
    let store = crate::store::Store::in_memory(Default::default());
    let snapshot = store.snapshot();
    let limit = CONTEXT_BYTES + PreparedView::header_bytes().unwrap() - 1;
    let preparation = Preparation::new(Control::none(), limit).unwrap();
    let before = preparation.inner_used();
    let owners = Arc::strong_count(&snapshot);
    assert!(matches!(
        GraphAccess::all().masked_controlled(&snapshot, &preparation),
        Err(Error::BudgetExceeded(_))
    ));
    assert_eq!(preparation.inner_used(), before);
    assert_eq!(Arc::strong_count(&snapshot), owners);
}

#[test]
fn capped_buffer_keeps_payload_charges_across_growth_and_refusal() {
    let prep = Preparation::new(Control::none(), 1024).unwrap();
    let baseline = prep.used();
    let mut rows = Buffer::new(&prep).unwrap();
    rows.reservation().grow_by(100).unwrap();
    for n in 0..5u64 {
        rows.push_capped(n, 5).unwrap();
    }
    let expected = baseline + 100 + 5 * size_of::<u64>() as u64;
    assert_eq!(prep.used(), expected);
    assert!(matches!(
        rows.push_capped(5, 5),
        Err(Error::BudgetExceeded(_))
    ));
    assert_eq!(&*rows, &[0, 1, 2, 3, 4]);
    assert_eq!(prep.used(), expected);
    drop(rows);
    assert_eq!(prep.used(), baseline);
}

#[test]
fn temporary_growth_releases_and_live_owners_share_one_allowance() {
    let preparation = Preparation::new(Control::none(), 8192).unwrap();
    let baseline = preparation.inner.used.load(Ordering::Relaxed);
    {
        let mut values = Buffer::new(&preparation).unwrap();
        for value in 0..96u64 {
            values.push(value).unwrap();
        }
        assert!(preparation.inner.peak.load(Ordering::Relaxed) > 128 * 8);
        assert!(preparation.inner.used.load(Ordering::Relaxed) > baseline);
        let free = preparation.inner.limit - preparation.inner.used.load(Ordering::Relaxed);
        let held = preparation.reserve(free).unwrap();
        assert!(matches!(
            preparation.reserve(1),
            Err(Error::BudgetExceeded(Budget {
                limit: 8192,
                requested: 8193,
                ..
            }))
        ));
        drop(held);
    }
    assert_eq!(preparation.inner.used.load(Ordering::Relaxed), baseline);
    let mut output = Exemptions::new(&preparation).unwrap();
    assert!(output.push(&"x".repeat(8192)).is_err());
    drop(output);
    assert_eq!(preparation.inner.used.load(Ordering::Relaxed), baseline);
}

#[test]
fn controlled_ordering_and_lossy_utf8_match_standard_results() {
    let preparation = Preparation::new(Control::none(), 1 << 20).unwrap();
    for bytes in [
        b"text".as_slice(),
        b"\xffa\xfe",
        b"\xf0\x9f\x92",
        b"\xf0\x9f\x92\xa1",
    ] {
        assert_eq!(
            lossy(bytes, &preparation).unwrap(),
            String::from_utf8_lossy(bytes)
        );
    }
    let mut bytes = vec![b'a'; 1023];
    bytes.extend_from_slice("💡".as_bytes());
    bytes.extend_from_slice(&[0xff, 0xfe]);
    assert_eq!(
        lossy(&bytes, &preparation).unwrap(),
        String::from_utf8_lossy(&bytes)
    );
    for len in [0usize, 1, 5, (1 << 14) + 3, 3 << 14, (5 << 14) + 17] {
        let mut keys: Vec<crate::index::Key> = (0..len as u64)
            .map(|i| {
                let x = i.wrapping_mul(0x9E37_79B9_7F4A_7C15);
                [x % 97, x >> 7, i % 5, 0]
            })
            .collect();
        let mut expected = keys.clone();
        expected.sort_unstable();
        let roomy = Preparation::new(Control::none(), 64 << 20).unwrap();
        sort_keys(&mut keys, &roomy).unwrap();
        assert_eq!(keys, expected, "{len} keys");
    }
    let mut values = vec![9, 1, 8, 0, 1, 4, 7];
    let mut expected = values.clone();
    expected.sort_unstable();
    sort_by(&mut values, &preparation, |a, b| Ok(a.cmp(b))).unwrap();
    assert_eq!(values, expected);
}

#[test]
fn child_with_control_enforces_parent_limit_after_expiry_and_bounds_concurrent_children() {
    let pool = crate::sparql::pool::QueryPool::new(16 << 20);
    let grant = Arc::new(pool.empty_grant());
    let root_cancel = Arc::new(std::sync::atomic::AtomicBool::new(false));
    // Build and charge the root BEFORE expiring its deadline so a slow runner
    // cannot hit `Error::Timeout` during setup.
    let mut root = Preparation::with_grant(
        Control::with_cancel(root_cancel.clone()),
        8192,
        grant.clone(),
    )
    .unwrap();
    // Simulate 5000 bytes retained on the root preparation.
    root.reserve_bytes(5000).unwrap();
    let past_deadline = std::time::Instant::now()
        .checked_sub(Duration::from_secs(1))
        .unwrap_or_else(std::time::Instant::now);
    root.inner
        .get_mut()
        .expect("unique root before creating Reservation")
        .control
        .deadline = Some(past_deadline);
    let retained = Reservation {
        preparation: root.clone(),
        bytes: 5000,
    };
    let baseline_used = root.inner.used.load(Ordering::Relaxed);
    let baseline_grant = grant.used();

    assert!(
        matches!(root.check(), Err(Error::Timeout)),
        "root preparation deadline must be expired before child_with_control"
    );
    root_cancel.store(true, Ordering::SeqCst);

    // Construct a child with a fresh live deadline and cancel flag.
    let cancel = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let mut fresh = Control::with_cancel(cancel.clone());
    fresh.deadline = Some(std::time::Instant::now() + Duration::from_secs(60));
    let child1 = root.child_with_control(fresh).unwrap();
    assert!(child1.check().is_ok());
    // Child1 cannot exceed the root's remaining headroom (8192 - used).
    let err = child1.reserve(4000).err().expect("expected budget error");
    assert!(matches!(
        err,
        Error::BudgetExceeded(Budget {
            kind: BudgetKind::Memory,
            ..
        })
    ));
    // Reserve 1000 bytes in child1; a second concurrent child shares the same remaining cap.
    let r1 = child1.reserve(1000).unwrap();
    let child2 = root.child_with_control(Control::none()).unwrap();
    let err2 = child2.reserve(2000).err().expect("expected budget error");
    assert!(matches!(
        err2,
        Error::BudgetExceeded(Budget {
            kind: BudgetKind::Memory,
            ..
        })
    ));
    // Cancelling child1's control stops child1 without affecting child2.
    cancel.store(true, Ordering::SeqCst);
    assert!(matches!(child1.check(), Err(Error::Cancelled)));
    assert!(child2.check().is_ok());

    drop((r1, child1, child2));
    assert_eq!(root.inner.used.load(Ordering::Relaxed), baseline_used);
    assert_eq!(grant.used(), baseline_grant);
    drop((retained, root));
    assert_eq!(grant.used(), 0);
    drop(grant);
    assert_eq!(pool.granted(), 0);
}

#[test]
fn c29_sorted_final_comparison_observes_cancellation() {
    let flag = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let preparation = Preparation::new(Control::with_cancel(flag.clone()), 4096).unwrap();
    let result = sort_by(&mut [1, 2], &preparation, |a, b| {
        flag.store(true, Ordering::Relaxed);
        Ok(a.cmp(b))
    });
    assert!(matches!(result, Err(Error::Cancelled)));
}

/// Counts what it admitted, and refuses past `limit`.
struct CountedExternal {
    limit: u64,
    held: std::cell::Cell<u64>,
}

impl CountedExternal {
    fn new(limit: u64) -> Self {
        Self {
            limit,
            held: std::cell::Cell::new(0),
        }
    }
}

impl ExternalBudget for CountedExternal {
    fn admit_external(&self, bytes: u64) -> Result<()> {
        let next = self.held.get() + bytes;
        if next > self.limit {
            return Err(Error::Cancelled);
        }
        self.held.set(next);
        Ok(())
    }

    fn release_external(&self, bytes: u64) {
        self.held.set(self.held.get() - bytes);
    }
}

#[test]
fn external_budget_tokens_charge_their_own_scope_when_scopes_nest() {
    let outer = CountedExternal::new(100);
    let inner = CountedExternal::new(100);
    with_external_budget(&outer, |outer_token| {
        outer_token.admit(10).unwrap();
        let ended = with_external_budget(&inner, |inner_token| {
            inner_token.admit(20).unwrap();
            // The enclosing scope's token still finds its budget under the inner scope.
            outer_token.admit(30).unwrap();
            outer_token.release(5);
            inner_token
        });
        assert!(ended.admit(1).is_err());
        ended.release(20);
        outer_token.admit(1).unwrap();
        assert!(matches!(outer_token.admit(100), Err(Error::Cancelled)));
    });
    assert_eq!(outer.held.get(), 36);
    assert_eq!(inner.held.get(), 20);
}

#[test]
fn external_budget_token_admits_nothing_after_its_scope_or_on_another_thread() {
    let budget = CountedExternal::new(100);
    let escaped = with_external_budget(&budget, |token| {
        std::thread::scope(|threads| {
            threads
                .spawn(move || {
                    assert!(token.admit(1).is_err());
                    token.release(1);
                    // Nor does it reach a scope of the other thread.
                    let other = CountedExternal::new(100);
                    with_external_budget(&other, |_| assert!(token.admit(1).is_err()));
                    assert_eq!(other.held.get(), 0);
                })
                .join()
                .unwrap();
        });
        token
    });
    assert!(escaped.admit(1).is_err());
    escaped.release(1);
    assert_eq!(budget.held.get(), 0);
}

#[test]
fn external_budget_scope_ends_on_unwind_and_restores_the_enclosing_one() {
    let outer = CountedExternal::new(100);
    let inner = CountedExternal::new(100);
    let escaped = std::cell::Cell::new(None);
    with_external_budget(&outer, |outer_token| {
        let unwound = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            with_external_budget(&inner, |inner_token| {
                escaped.set(Some(inner_token));
                panic!("inner scope unwind");
            })
        }));
        assert!(unwound.is_err());
        assert!(escaped.get().unwrap().admit(1).is_err());
        outer_token.admit(7).unwrap();
    });
    assert!(!ACTIVE_EXTERNAL.is_set());
    assert_eq!(outer.held.get(), 7);
    assert_eq!(inner.held.get(), 0);
}
