use super::*;
use crate::task::{Control, Progress};
use std::sync::mpsc;
use std::time::{Duration, Instant};

fn cache_key(
    access: &GraphAccess,
    rules: &TripleRules,
    preparation: &Preparation,
) -> Result<(String, Reservation)> {
    cache_key_with_evidence(access, Some(rules), None, preparation)
}

fn view() -> GraphAccess {
    GraphAccess::with_triples(
        Graphs::All,
        Graphs::none(),
        TripleRules {
            rules: vec![Rule {
                protection: Arc::new(Protection {
                    name: "secret".into(),
                    predicates: Some(vec!["urn:p".into()]),
                    classes: None,
                    subclasses: false,
                    graphs: None,
                    pattern: None,
                    prefixes: Default::default(),
                    hide_inferences: false,
                }),
                read: Graphs::none(),
                write: Graphs::none(),
            }],
            caller: Caller::default(),
            limits: Limits::default(),
        },
    )
}

#[test]
fn actual_held_mask_slot_observes_cancel_deadline_and_no_wait_before_release() {
    for mode in 0..3 {
        let store = crate::store::Store::in_memory(Default::default());
        crate::sparql::update::update(
            &store,
            "INSERT DATA { <urn:s> <urn:p> <urn:o> }",
            &Default::default(),
        )
        .unwrap();
        let snap = store.snapshot();
        let view = view();
        let prep = Preparation::new(Control::none(), 8 << 20).unwrap();
        let (key, _key_held) = cache_key(&view, view.triples.as_ref().unwrap(), &prep).unwrap();
        let _live_holder = view.masked_controlled(&snap, &prep).unwrap();
        let slot = snap
            .counts
            .prepared_mask_slot(&key, crate::text::MaskTextIdentity::of(&snap), &prep)
            .unwrap()
            .unwrap();
        let held = slot.lock();
        let (entered_tx, entered_rx) = mpsc::sync_channel(1);
        let control = Control {
            progress: Progress::new(move |_, message| {
                if message == "waiting for view preparation" {
                    let _ = entered_tx.try_send(());
                }
            }),
            deadline: (mode == 1).then(|| Instant::now() + Duration::from_millis(300)),
            ..Control::none()
        };
        let deadline = control.deadline;
        let cancel = control.cancel.clone();
        let (done_tx, done_rx) = mpsc::sync_channel(1);
        let worker = std::thread::spawn(move || {
            let prep = Preparation::new(control, 8 << 20)
                .unwrap()
                .with_no_wait(mode == 2);
            done_tx
                .send(view.masked_controlled(&snap, &prep).map(drop))
                .unwrap();
        });
        let entered = if mode != 2 {
            entered_rx.recv_timeout(Duration::from_secs(2)).is_ok()
        } else {
            true
        };
        if mode == 0 {
            cancel.cancel();
        }
        if let Some(deadline) = deadline {
            while let Some(remaining) = deadline.checked_duration_since(Instant::now()) {
                std::thread::park_timeout(remaining);
            }
        }
        // The physical mutex is still held here. Cleanup releases it only
        // after the bounded call has been required to settle.
        let result = done_rx.recv_timeout(Duration::from_secs(2));
        drop(held);
        worker.join().unwrap();
        assert!(entered, "the actual failed try_lock was not observed");
        let result =
            result.expect("view preparation did not settle while the real mask slot was held");
        match mode {
            0 => assert!(matches!(result, Err(Error::Cancelled))),
            1 => assert!(matches!(result, Err(Error::Timeout))),
            _ => assert!(
                matches!(result, Err(Error::Invalid(ref message)) if message.contains("no_wait"))
            ),
        }
    }
}

#[test]
fn the_view_reserves_at_least_every_delta_node_its_mask_owns() {
    let store = crate::store::Store::in_memory(Default::default());
    for chunk in 0..3 {
        let rows: String = (chunk * 4000..(chunk + 1) * 4000)
            .map(|i| {
                let p = if i % 7 == 0 { "urn:p" } else { "urn:q" };
                format!("<urn:s{i}> <{p}> <urn:o{i}> . ")
            })
            .collect();
        crate::sparql::update::update(
            &store,
            &format!("INSERT DATA {{ {rows} }}"),
            &Default::default(),
        )
        .unwrap();
    }
    // half of the hidden quads come from the delta and half from the base
    store.compact().unwrap();
    let rows: String = (12_000..16_000)
        .map(|i| {
            let p = if i % 7 == 0 { "urn:p" } else { "urn:q" };
            format!("<urn:s{i}> <{p}> <urn:o{i}> . ")
        })
        .collect();
    crate::sparql::update::update(
        &store,
        &format!("INSERT DATA {{ {rows} }}"),
        &Default::default(),
    )
    .unwrap();
    let snap = store.snapshot();
    let legacy = view().masked(&snap).unwrap();
    let prep = Preparation::new(Control::none(), 64 << 20).unwrap();
    let before = prep.inner_used();
    let prepared = view().masked_controlled(&snap, &prep).unwrap();
    let owned = prepared
        .snapshot()
        .delta
        .unshared_bytes(|| Ok(()))
        .unwrap()
        .0;
    let mask = prepared.snapshot().mask.as_ref().unwrap();
    assert!(owned > 0);
    assert!(mask.retained >= owned);
    assert!(prep.inner_used() - before >= mask_storage(prepared.snapshot()));
    assert_eq!(prepared.snapshot().len(), legacy.len());
    let legacy_mask = legacy.mask.as_ref().unwrap();
    assert!(legacy_mask.retained >= legacy.delta.unshared_bytes(|| Ok(())).unwrap().0);
    drop(prepared);
    assert_eq!(prep.inner_used(), before);
}

fn two_base_quads() -> Arc<Snapshot> {
    let store = crate::store::Store::in_memory(Default::default());
    crate::sparql::update::update(
        &store,
        "INSERT DATA { <urn:s> <urn:p> 1, 2 }",
        &Default::default(),
    )
    .unwrap();
    store.compact().unwrap();
    store.snapshot()
}

fn hide_base_quads(
    snap: &Snapshot,
    preparation: &Preparation,
) -> Result<(Arc<Snapshot>, Reservation)> {
    let mut hidden = Buffer::new(preparation)?;
    snap.for_each_quad(|quad| hidden.push(Perm::Spo.to_key(quad)))?;
    assert_eq!(hidden.len(), 2);
    apply_controlled(snap, hidden, "test", preparation)
}

#[test]
fn mask_writes_fit_under_a_tight_backing_grant() {
    let snap = two_base_quads();
    let bound = permutation_mutation_bound(
        &snap.delta.ins[Perm::Spo.index()],
        &snap.delta.del[Perm::Spo.index()],
    );
    // The grant can admit one mutation at a time, even after earlier writers keep
    // copies, but it cannot admit the first writer's two-mutation batch.
    let pool = crate::sparql::pool::QueryPool::new(bound * 19 / 10);
    let grant = Arc::new(pool.empty_grant());
    let preparation = Preparation::with_grant(Control::none(), 1 << 30, grant.clone()).unwrap();
    let before = grant.used();
    let (masked, held) = hide_base_quads(&snap, &preparation).unwrap();
    assert_eq!(masked.len(), 0);
    assert!(masked.delta.del.iter().all(|set| set.len() == 2));
    assert_eq!(grant.used() - before, held.bytes());
    drop(masked);
    drop(held);
    assert_eq!(grant.used(), before);
}

#[test]
fn parallel_mask_retries_serially_after_a_later_batch_is_refused() {
    use sparkles_budget::{MemoryDomain, ParentRefused, Scope};
    use std::sync::atomic::{AtomicBool, AtomicU64};

    let snap = two_base_quads();
    let initial_bound = permutation_mutation_bound(&KeySet::new(), &KeySet::new());
    let later_bound = initial_bound + KeySet::level_bound();
    let refused = Arc::new(AtomicBool::new(false));
    let used = Arc::new(AtomicU64::new(0));
    let admitted = used.clone();
    let released = used.clone();
    let hit = refused.clone();
    // Simulate a transient backing refusal after a parallel writer has kept the
    // first deletion leaf. The next reservation of the same size can succeed.
    let parent = MemoryDomain::unpooled().parent(
        move |bytes| {
            if bytes == later_bound && !hit.swap(true, Ordering::Relaxed) {
                return Err(ParentRefused::Limit {
                    limit: later_bound - 1,
                    requested: later_bound,
                    scope: Scope::Work,
                });
            }
            admitted.fetch_add(bytes, Ordering::Relaxed);
            Ok(())
        },
        move |bytes| {
            released.fetch_sub(bytes, Ordering::Relaxed);
        },
    );
    let preparation = Preparation::for_view_rebuild(
        &crate::sparql::QueryOptions {
            cancel: Some(Arc::new(AtomicBool::new(false))),
            max_memory_bytes: Some(8 * initial_bound),
            ..Default::default()
        },
        parent,
        None,
    )
    .unwrap();
    let before = used.load(Ordering::Relaxed);
    let (masked, held) = hide_base_quads(&snap, &preparation).unwrap();
    assert!(refused.load(Ordering::Relaxed));
    assert_eq!(masked.len(), 0);
    assert!(masked.delta.del.iter().all(|set| set.len() == 2));
    assert_eq!(used.load(Ordering::Relaxed) - before, held.bytes());
    drop(masked);
    drop(held);
    assert_eq!(used.load(Ordering::Relaxed), before);
}

#[test]
fn a_writer_refused_mid_mask_keeps_the_charge_for_the_nodes_it_wrote() {
    // A refused batch must not release the admission of nodes that stay alive in
    // the caller's delta, or other writers could reuse it while they exist.
    let key = |i: u64| [i, 1, i, 0];
    let base: KeySet = (0..20_000).map(|i| key(i * 2)).collect();
    let hidden: Vec<Key> = (0..20_000).map(|i| key(i * 2 + 1)).collect();
    let inserted = vec![false; hidden.len()];
    let prep = Preparation::new(Control::none(), 512 << 10).unwrap();
    let mut ins = KeySet::new();
    let mut del = base.clone();
    let mut copies = prep.reserve(0).unwrap();
    let result = write_permutation(
        Perm::Spo,
        &mut ins,
        &mut del,
        &hidden,
        &inserted,
        &prep,
        &mut copies,
    );
    assert!(
        matches!(result, Err(Error::BudgetExceeded(_))),
        "{result:?}"
    );
    let (owned, _) = del.unshared_bytes(|| Ok(())).unwrap();
    assert!(owned > 0);
    assert!(
        prep.inner_used() >= owned,
        "charged {} for {owned} live bytes",
        prep.inner_used()
    );
    drop((ins, del));
    drop(copies);
}

#[test]
fn statistics_of_one_large_predicate_poll_the_controls() {
    // One predicate with many distinct subjects and objects is one statistics
    // update, which must still poll its controls as it goes.
    let store = crate::store::Store::in_memory(Default::default());
    let rows: String = (0..20_000)
        .map(|i| format!("<urn:s{i}> <urn:p> <urn:o{i}> . "))
        .collect();
    crate::sparql::update::update(
        &store,
        &format!("INSERT DATA {{ {rows} }}"),
        &Default::default(),
    )
    .unwrap();
    let mut delta = store.snapshot().delta.clone();
    let hidden: Vec<Key> = delta.ins[Perm::Spo.index()].iter().copied().collect();
    assert_eq!(hidden.len(), 20_000);
    let inserted = vec![true; hidden.len()];
    let prep = Preparation::new(Control::none(), 64 << 20).unwrap();
    let mut checks = 0usize;
    forget_removed(&mut delta, &hidden, &inserted, &prep, &mut || {
        checks += 1;
        Ok(())
    })
    .unwrap();
    // two lists of 20,000 values, polled at least every 1024 steps
    assert!(checks >= 2 * 20_000 / 1024, "{checks} checks");
    let mut refused = 0usize;
    let cancelled = forget_removed(&mut delta.clone(), &hidden, &inserted, &prep, &mut || {
        refused += 1;
        if refused > 20 {
            Err(Error::Cancelled)
        } else {
            Ok(())
        }
    });
    assert!(matches!(cancelled, Err(Error::Cancelled)));
}

#[test]
fn a_statistics_update_refused_while_probing_changes_nothing() {
    // The delta's own update polls while it probes subjects and then objects, and
    // a refusal there leaves the predicate's statistics as they were.
    let store = crate::store::Store::in_memory(Default::default());
    let rows: String = (0..20_000)
        .map(|i| format!("<urn:s{i}> <urn:p> <urn:o{i}> . "))
        .collect();
    crate::sparql::update::update(
        &store,
        &format!("INSERT DATA {{ {rows} }}"),
        &Default::default(),
    )
    .unwrap();
    let delta = store.snapshot().delta.clone();
    let keys: Vec<Key> = delta.ins[Perm::Pso.index()].iter().copied().collect();
    let p = keys[0][0];
    let mut subjects: Vec<u64> = keys.iter().map(|k| k[1]).collect();
    let mut objects: Vec<u64> = keys.iter().map(|k| k[2]).collect();
    subjects.dedup();
    objects.sort_unstable();
    objects.dedup();
    assert_eq!((subjects.len(), objects.len()), (20_000, 20_000));
    let n = keys.len() as u64;
    let before = *delta.predicate(p).unwrap();
    // unchecked, the update lowers the count
    let mut changed = delta.clone();
    changed
        .forget_removed(p, n / 2, &subjects, &objects, &mut || Ok(()))
        .unwrap();
    assert_ne!(*changed.predicate(p).unwrap(), before);
    // 20 polls cover the subjects and 20 more the objects
    for refuse_at in [3usize, 23] {
        let mut target = delta.clone();
        let mut calls = 0usize;
        let result = target.forget_removed(p, n / 2, &subjects, &objects, &mut || {
            calls += 1;
            if calls == refuse_at {
                Err(Error::Cancelled)
            } else {
                Ok(())
            }
        });
        assert!(
            matches!(result, Err(Error::Cancelled)),
            "refusal at poll {refuse_at}: {result:?} after {calls} polls"
        );
        assert_eq!(*target.predicate(p).unwrap(), before);
    }
}

#[test]
fn returned_view_owns_its_allowance_and_releases_it_on_drop() {
    let store = crate::store::Store::in_memory(Default::default());
    crate::sparql::update::update(
        &store,
        "INSERT DATA { <urn:s> <urn:p> <urn:o> }",
        &Default::default(),
    )
    .unwrap();
    let prep = Preparation::new(Control::none(), 8 << 20).unwrap();
    let baseline = prep.reserve(0).unwrap();
    let view = view().masked_controlled(&store.snapshot(), &prep).unwrap();
    // A live returned owner leaves less than the complete cap available.
    assert!(prep.reserve((8 << 20) - 256).is_err());
    drop(view);
    let all = prep.reserve((8 << 20) - 256).unwrap();
    drop(all);
    drop(baseline);
}

#[test]
fn cancellation_during_ordering_installs_no_partial_cache_entry() {
    let store = crate::store::Store::in_memory(Default::default());
    crate::sparql::update::update(
        &store,
        "INSERT DATA { <urn:s> <urn:p> <urn:o> }",
        &Default::default(),
    )
    .unwrap();
    let snap = store.snapshot();
    let view = view();
    let control = Control::none();
    let cancel = control.cancel.clone();
    let control = Control {
        progress: Progress::new(move |_, stage| {
            if stage == "ordering permission mask" {
                cancel.cancel();
            }
        }),
        ..control
    };
    let preparation = Preparation::new(control, 8 << 20).unwrap();
    assert!(matches!(
        view.masked_controlled(&snap, &preparation),
        Err(Error::Cancelled)
    ));
    let clean = Preparation::new(Control::none(), 8 << 20).unwrap();
    let (key, _held) = cache_key(&view, view.triples.as_ref().unwrap(), &clean).unwrap();
    assert!(
        snap.counts
            .prepared_mask_slot(&key, crate::text::MaskTextIdentity::of(&snap), &clean)
            .unwrap()
            .is_none()
    );
    let completed = view.masked_controlled(&snap, &clean).unwrap();
    assert_eq!(completed.snapshot().len(), 0);
}
#[test]
fn long_policy_serialization_observes_cancel_and_deadline_before_publication() {
    use std::sync::atomic::{AtomicBool, Ordering};
    for deadline_mode in [false, true] {
        let store = crate::store::Store::in_memory(Default::default());
        crate::sparql::update::update(
            &store,
            "INSERT DATA { <urn:s> <urn:p> <urn:o> }",
            &Default::default(),
        )
        .unwrap();
        let snap = store.snapshot();
        let mut access = view();
        Arc::make_mut(&mut Arc::make_mut(access.triples.as_mut().unwrap()).rules[0].protection)
            .name = "printable-policy".repeat(16_384);
        let seen = Arc::new(AtomicBool::new(false));
        let observed = seen.clone();
        let control = Control::none();
        let cancel = control.cancel.clone();
        let deadline = deadline_mode.then(|| Instant::now() + Duration::from_millis(200));
        let control = Control {
            deadline,
            progress: Progress::new(move |_, message| {
                if message == "serializing permission policy"
                    && !observed.swap(true, Ordering::SeqCst)
                {
                    if let Some(deadline) = deadline {
                        while let Some(left) = deadline.checked_duration_since(Instant::now()) {
                            std::thread::park_timeout(left);
                        }
                    } else {
                        cancel.cancel();
                    }
                }
            }),
            ..control
        };
        let preparation = Preparation::new(control, 16 << 20).unwrap();
        let result = access.masked_controlled(&snap, &preparation);
        assert!(
            seen.load(Ordering::SeqCst),
            "no checkpoint after actual bounded policy serialization"
        );
        assert!(if deadline_mode {
            matches!(result, Err(Error::Timeout))
        } else {
            matches!(result, Err(Error::Cancelled))
        });
        let clean = Preparation::new(Control::none(), 16 << 20).unwrap();
        let (key, _held) = cache_key(&access, access.triples.as_ref().unwrap(), &clean).unwrap();
        assert!(
            snap.counts
                .prepared_mask_slot(&key, crate::text::MaskTextIdentity::of(&snap), &clean)
                .unwrap()
                .is_none()
        );
        assert_eq!(store.snapshot().len(), 1);
    }
}

fn owned_by(user: &str) -> GraphAccess {
    GraphAccess::with_triples(
        Graphs::All,
        Graphs::none(),
        TripleRules {
            rules: vec![Rule {
                protection: Arc::new(Protection {
                    name: "owned".into(),
                    predicates: Some(vec!["urn:p".into()]),
                    classes: None,
                    subclasses: false,
                    graphs: None,
                    pattern: Some("?s <urn:owner> ?user".into()),
                    prefixes: Default::default(),
                    hide_inferences: false,
                }),
                read: Graphs::none(),
                write: Graphs::none(),
            }],
            caller: Caller {
                user: Some(user.into()),
                ..Caller::default()
            },
            limits: Limits::default(),
        },
    )
}

fn quads(snap: &Snapshot) -> Vec<[Id; 4]> {
    let mut out = Vec::new();
    snap.for_each_quad(|q| {
        out.push(*q);
        Ok(())
    })
    .unwrap();
    out.sort_unstable();
    out
}

#[test]
fn protection_patterns_hide_what_the_legacy_mask_hides_and_key_their_caller() {
    let store = crate::store::Store::in_memory(Default::default());
    crate::sparql::update::update(
        &store,
        r#"INSERT DATA { <urn:a> <urn:p> 1 . <urn:b> <urn:p> 2 .
                <urn:a> <urn:owner> "alice" . <urn:b> <urn:owner> "bob" .
                <urn:d> <urn:p> 4 . <urn:d> <urn:owner> "q\"\\\n\u0000\u007Fx" .
                GRAPH <urn:g> { <urn:c> <urn:p> 3 . <urn:c> <urn:owner> "alice" } }"#,
        &Default::default(),
    )
    .unwrap();
    let snap = store.snapshot();
    let all = quads(&snap);
    // The last caller's value needs escaping in the pattern's query and still reads
    // as itself, so it sees its one triple.
    for (user, expected) in [
        ("alice", 2),
        ("bob", 3),
        ("carol", 4),
        ("q\"\\\n\u{0}\u{7f}x", 3),
    ] {
        let access = owned_by(user);
        let legacy = quads(&access.masked(&snap).unwrap());
        let prep = Preparation::new(Control::none(), 8 << 20).unwrap();
        let view = access.masked_controlled(&snap, &prep).unwrap();
        assert_eq!(quads(view.snapshot()), legacy, "{user:?}");
        assert_eq!(all.len() - legacy.len(), expected, "{user:?}");
    }
    let prep = Preparation::new(Control::none(), 8 << 20).unwrap();
    let alice = owned_by("alice");
    let bob = owned_by("bob");
    let (a, _a_held) = cache_key(&alice, alice.triples.as_ref().unwrap(), &prep).unwrap();
    let (b, _b_held) = cache_key(&bob, bob.triples.as_ref().unwrap(), &prep).unwrap();
    assert_ne!(a, b, "a pattern's mask is keyed by its caller");
}

#[test]
fn pattern_preparation_skips_unreadable_rules_and_uses_graph_ids_for_cross_graph_patterns() {
    let dir = tempfile::tempdir().unwrap();
    let g_readable = "urn:g:readable";
    let g_empty_ok = "urn:g:empty-ok";
    let g_meta = "urn:g:meta";
    {
        let store = crate::store::Store::open(dir.path(), Default::default()).unwrap();
        let mut trig = format!(
            "<urn:d1> <urn:secret:p> \"1\" ; <urn:secret:p2> \"1\" .\n\
                 <urn:d2> <urn:secret:p> \"2\" .\n\
                 <urn:r1> <urn:approved> \"alice\" .\n\
                 GRAPH <{g_readable}> {{\n\
                     <urn:r1> <urn:secret:p> \"1\" ; <urn:secret:p2> \"1\" .\n\
                     <urn:r2> <urn:secret:p> \"2\" .\n\
                 }}\n\
                 GRAPH <{g_empty_ok}> {{\n\
                     <urn:e1> <urn:plain:p> \"ok\" .\n\
                 }}\n\
                 GRAPH <{g_meta}> {{\n\
                     <urn:d1> <urn:approved> \"alice\" .\n\
                     <{g_meta}> <urn:enabled> \"yes\" .\n\
                 }}\n"
        );
        // 16 denied graphs * 64 KiB = ~1 MiB of denied graph IRIs, well above the
        // 512 KiB preparation budget used below.
        let pad = "x".repeat(64 * 1024);
        for i in 0..16 {
            trig.push_str(&format!(
                "GRAPH <urn:g:denied-{i:02}-{pad}> {{\n\
                         <urn:hidden:{i}> <urn:only-denied:p> \"x\" ; <urn:secret:p> \"x\" .\n\
                     }}\n"
            ));
        }
        crate::sparql::update::update(
            &store,
            &format!("INSERT DATA {{ {trig} }}"),
            &Default::default(),
        )
        .unwrap();
        store.compact().unwrap();
    }

    let store = crate::store::Store::open(dir.path(), Default::default()).unwrap();
    let snap = store.snapshot();
    assert!(snap.delta.is_empty(), "expected compacted base-only store");

    // 1. No readable covered candidate: pattern evaluation is skipped completely.
    //    Even with `max_pattern_rows: 0` and ~1 MiB of denied graph IRIs, a narrow
    //    exact allowlist succeeds under a 512 KiB cap.
    let skip_access = GraphAccess::with_triples(
        Graphs::Only(GraphRule::new([g_empty_ok], &[])),
        Graphs::none(),
        TripleRules {
            rules: vec![Rule {
                protection: Arc::new(Protection {
                    name: "skip-unreadable".into(),
                    predicates: Some(vec!["urn:only-denied:p".into()]),
                    classes: None,
                    subclasses: false,
                    graphs: None,
                    pattern: Some("FILTER(false)".into()),
                    prefixes: Default::default(),
                    hide_inferences: false,
                }),
                read: Graphs::none(),
                write: Graphs::none(),
            }],
            caller: Caller::default(),
            limits: Limits {
                max_pattern_rows: 0,
                ..Limits::default()
            },
        },
    );
    let skip_prep = Preparation::new(Control::none(), 512 << 10).unwrap();
    let skip_view = skip_access.masked_controlled(&snap, &skip_prep).unwrap();
    assert!(
        skip_view
            .snapshot()
            .mask
            .as_ref()
            .unwrap()
            .hidden
            .is_empty()
    );

    // 2. Active cross-graph pattern: default-graph fact unlocks named-graph triple,
    //    named-graph fact unlocks default-graph triple, and explicit `GRAPH <g_meta>`
    //    works via graph-ID dataset setup without copying the ~1 MiB of denied IRIs.
    let mut readable_rule = GraphRule::new([g_readable], &[]);
    readable_rule.default_graph = true;
    let active_access = GraphAccess::with_triples(
        Graphs::Only(readable_rule.clone()),
        Graphs::none(),
        TripleRules {
            rules: vec![Rule {
                protection: Arc::new(Protection {
                    name: "cross-graph-pattern".into(),
                    predicates: Some(vec!["urn:secret:p".into()]),
                    classes: None,
                    subclasses: false,
                    graphs: None,
                    pattern: Some(format!(
                        "?s <urn:approved> ?user . GRAPH <{g_meta}> {{ <{g_meta}> <urn:enabled> \"yes\" }}"
                    )),
                    prefixes: Default::default(),
                    hide_inferences: false,
                }),
                read: Graphs::none(),
                write: Graphs::none(),
            }],
            caller: Caller {
                user: Some("alice".into()),
                ..Caller::default()
            },
            limits: Limits::default(),
        },
    );
    let active_prep = Preparation::new(Control::none(), 512 << 10).unwrap();
    let active_view = active_access
        .masked_controlled(&snap, &active_prep)
        .unwrap();
    let legacy = active_access.masked(&snap).unwrap();
    assert_eq!(quads(active_view.snapshot()), quads(&legacy));
    // Exactly `<urn:d2>` (default graph) and `<urn:r2>` (`g_readable`) are hidden.
    assert_eq!(
        active_view.snapshot().mask.as_ref().unwrap().hidden.len(),
        2
    );

    // 3. Zero-variable pattern returning `Pass::All` stops early across multiple
    //    predicate ranges without scanning remaining candidates and hides nothing.
    let pass_all_access = GraphAccess::with_triples(
        Graphs::Only(readable_rule),
        Graphs::none(),
        TripleRules {
            rules: vec![Rule {
                protection: Arc::new(Protection {
                    name: "pass-all-pattern".into(),
                    predicates: Some(vec!["urn:secret:p".into(), "urn:secret:p2".into()]),
                    classes: None,
                    subclasses: false,
                    graphs: None,
                    pattern: Some(format!(
                        "GRAPH <{g_meta}> {{ <{g_meta}> <urn:enabled> \"yes\" }}"
                    )),
                    prefixes: Default::default(),
                    hide_inferences: false,
                }),
                read: Graphs::none(),
                write: Graphs::none(),
            }],
            caller: Caller::default(),
            limits: Limits::default(),
        },
    );
    let pass_all_prep = Preparation::new(Control::none(), 512 << 10).unwrap();
    let (pass_all_view, ranges, visits) =
        observe_hidden_scan(|| pass_all_access.masked_controlled(&snap, &pass_all_prep));
    let pass_all_view = pass_all_view.unwrap();
    assert!(
        pass_all_view
            .snapshot()
            .mask
            .as_ref()
            .unwrap()
            .hidden
            .is_empty()
    );
    assert!(
        ranges == 1 && visits == 1,
        "Pass::All must stop after the first readable candidate range (ranges={ranges}, visits={visits})"
    );
}

thread_local! {
    static HIDDEN_SCAN: std::cell::Cell<Option<(usize, usize)>> = const { std::cell::Cell::new(None) };
}

pub(super) fn record_hidden_range() {
    HIDDEN_SCAN.with(|cell| {
        if let Some((ranges, visits)) = cell.get() {
            cell.set(Some((ranges + 1, visits)));
        }
    });
}

pub(super) fn record_hidden_visit() {
    HIDDEN_SCAN.with(|cell| {
        if let Some((ranges, visits)) = cell.get() {
            cell.set(Some((ranges, visits + 1)));
        }
    });
}

fn observe_hidden_scan<T>(f: impl FnOnce() -> T) -> (T, usize, usize) {
    struct Reset(Option<(usize, usize)>);
    impl Drop for Reset {
        fn drop(&mut self) {
            HIDDEN_SCAN.with(|cell| cell.set(self.0));
        }
    }
    let prev = HIDDEN_SCAN.with(|cell| cell.replace(Some((0, 0))));
    let _reset = Reset(prev);
    let out = f();
    let (ranges, visits) = HIDDEN_SCAN.with(|cell| cell.get()).unwrap();
    (out, ranges, visits)
}

#[test]
fn blank_node_graph_witness_agrees_across_controlled_legacy_and_write_checks() {
    use crate::io::{RdfFormat, Source};
    use oxrdf::NamedNode;

    let g_reports = "urn:g:reports";
    let trig = format!(
        "<{g_reports}> {{ <urn:report> <urn:secret:p> \"v1\" . }}\n\
             _:witness {{ <urn:report> <urn:approved> \"alice\" . }}\n"
    );
    for union_default_graph in [false, true] {
        let store = crate::store::Store::in_memory(crate::store::StoreOptions {
            union_default_graph,
            ..Default::default()
        });
        store
            .load(&[Source::from_bytes(
                trig.as_bytes().to_vec(),
                RdfFormat::TriG,
                None,
            )])
            .unwrap();

        for compacted in [false, true] {
            if compacted {
                store.compact().unwrap();
            }
            let snap = store.snapshot();
            let pred_id = snap.lookup_iri("urn:secret:p").unwrap();
            let graph_term = Term::NamedNode(NamedNode::new_unchecked(g_reports));
            let mut protected_quad = None;
            snap.for_each_quad(|q| {
                if q[1] == pred_id {
                    protected_quad = Some(*q);
                }
                Ok(())
            })
            .unwrap();
            let protected_quad = protected_quad.expect("protected quad present");

            let make_access = |user: &str| {
                let read_write = Graphs::Only(GraphRule::new([g_reports], &[]));
                GraphAccess::with_triples(
                    read_write.clone(),
                    read_write,
                    TripleRules {
                        rules: vec![Rule {
                            protection: Arc::new(Protection {
                                name: "approved-report".into(),
                                predicates: Some(vec!["urn:secret:p".into()]),
                                classes: None,
                                subclasses: false,
                                graphs: None,
                                pattern: Some("?s <urn:approved> ?user".into()),
                                prefixes: Default::default(),
                                hide_inferences: false,
                            }),
                            read: Graphs::none(),
                            write: Graphs::none(),
                        }],
                        caller: Caller {
                            user: Some(user.into()),
                            ..Caller::default()
                        },
                        limits: Limits::default(),
                    },
                )
            };

            for (user, allowed) in [("alice", true), ("bob", false)] {
                let access = make_access(user);
                let prep = Preparation::new(Control::none(), 8 << 20).unwrap();
                let controlled = access.masked_controlled(&snap, &prep).unwrap();
                let legacy = access.masked(&snap).unwrap();
                assert_eq!(
                    quads(controlled.snapshot()),
                    quads(&legacy),
                    "controlled vs legacy parity failed for {user} (union={union_default_graph}, compacted={compacted})"
                );
                let expected_hidden = if allowed { 0 } else { 1 };
                assert_eq!(
                    controlled.snapshot().mask.as_ref().unwrap().hidden.len(),
                    expected_hidden,
                    "unexpected controlled mask for {user} (union={union_default_graph}, compacted={compacted})"
                );
                assert_eq!(
                    legacy.mask.as_ref().unwrap().hidden.len(),
                    expected_hidden,
                    "unexpected legacy mask for {user} (union={union_default_graph}, compacted={compacted})"
                );

                // Direct WriteCheck verdict on the same snapshot and protection.
                let mut write_check =
                    WriteCheck::new(access.triples.as_ref().unwrap(), snap.clone())
                        .unwrap()
                        .expect("protection limits writes");
                let check_res =
                    write_check.check(protected_quad, "urn:secret:p", Some(&graph_term));
                if allowed {
                    check_res.expect("authorized write check should pass");
                } else {
                    assert!(
                        matches!(check_res, Err(Error::NotPermitted(_))),
                        "unauthorized write check should be refused, got {check_res:?}"
                    );
                }

                // End-to-end SPARQL update under the same protection and graph grants.
                let update_opts = crate::sparql::QueryOptions {
                    graphs: Some(Arc::new(access)),
                    ..Default::default()
                };
                let update_res = crate::sparql::update::update(
                    &store,
                    &format!(
                        "INSERT DATA {{ GRAPH <{g_reports}> {{ <urn:report> <urn:secret:p> \"v2\" }} }}"
                    ),
                    &update_opts,
                );
                if allowed {
                    update_res.expect("authorized update should pass");
                    crate::sparql::update::update(
                            &store,
                            &format!(
                                "DELETE DATA {{ GRAPH <{g_reports}> {{ <urn:report> <urn:secret:p> \"v2\" }} }}"
                            ),
                            &Default::default(),
                        )
                        .unwrap();
                } else {
                    assert!(
                        matches!(update_res, Err(Error::NotPermitted(_))),
                        "unauthorized update should be refused, got {update_res:?}"
                    );
                }
            }
        }
    }
}

#[test]
fn pass_all_pattern_stops_inner_scan_and_outer_loops_early() {
    let g_readable = "urn:g:readable";
    let g_meta = "urn:g:meta";
    let store = crate::store::Store::in_memory(Default::default());
    let mut trig = format!(
        "GRAPH <{g_meta}> {{ <{g_meta}> <urn:enabled> \"yes\" . }}\n\
             GRAPH <{g_readable}> {{\n"
    );
    for m in 0..3 {
        trig.push_str(&format!(
            "  <urn:m{m}> <http://www.w3.org/1999/02/22-rdf-syntax-ns#type> <urn:SecretClass> .\n"
        ));
        for p in 0..3 {
            for v in 0..4 {
                trig.push_str(&format!("  <urn:m{m}> <urn:secret:p{p}> \"v{v}\" .\n"));
            }
        }
    }
    trig.push_str("}\n");
    crate::sparql::update::update(
        &store,
        &format!("INSERT DATA {{ {trig} }}"),
        &Default::default(),
    )
    .unwrap();
    store.compact().unwrap();
    let snap = store.snapshot();

    let pattern = format!("GRAPH <{g_meta}> {{ <{g_meta}> <urn:enabled> \"yes\" }}");
    let readable_only = Graphs::Only(GraphRule::new([g_readable], &[]));

    let cases = [
        (
            "pass-all-predicates",
            readable_only.clone(),
            Some(vec![
                "urn:secret:p0".into(),
                "urn:secret:p1".into(),
                "urn:secret:p2".into(),
            ]),
            None,
        ),
        (
            "pass-all-class-and-predicates",
            readable_only.clone(),
            Some(vec![
                "urn:secret:p0".into(),
                "urn:secret:p1".into(),
                "urn:secret:p2".into(),
            ]),
            Some(vec!["urn:SecretClass".into()]),
        ),
        (
            "pass-all-class-only",
            readable_only,
            None,
            Some(vec!["urn:SecretClass".into()]),
        ),
        ("pass-all-unscoped", Graphs::All, None, None),
    ];

    for (name, read_graphs, predicates, classes) in cases {
        let access = GraphAccess::with_triples(
            read_graphs,
            Graphs::none(),
            TripleRules {
                rules: vec![Rule {
                    protection: Arc::new(Protection {
                        name: name.into(),
                        predicates,
                        classes,
                        subclasses: false,
                        graphs: None,
                        pattern: Some(pattern.clone()),
                        prefixes: Default::default(),
                        hide_inferences: false,
                    }),
                    read: Graphs::none(),
                    write: Graphs::none(),
                }],
                caller: Caller::default(),
                limits: Limits::default(),
            },
        );
        let prep = Preparation::new(Control::none(), 8 << 20).unwrap();
        let (view, ranges, visits) = observe_hidden_scan(|| access.masked_controlled(&snap, &prep));
        let view = view.unwrap();
        assert!(
            view.snapshot().mask.as_ref().unwrap().hidden.is_empty(),
            "{name}: expected empty mask"
        );
        assert_eq!(
            ranges, 1,
            "{name}: Pass::All must break out of outer range loop after first range"
        );
        assert_eq!(
            visits, 1,
            "{name}: Pass::All must stop inner scan after first matching candidate"
        );
    }
}

#[test]
fn count_cache_masks_do_not_outlive_prepared_view_or_legacy_caller() {
    let store = crate::store::Store::in_memory(Default::default());
    crate::sparql::update::update(
        &store,
        "INSERT DATA { <urn:s> <urn:p> <urn:o> ; <urn:q> <urn:v> }",
        &Default::default(),
    )
    .unwrap();
    let snap = store.snapshot();
    let policy = Arc::new(view());

    // Controlled legacy path deduplicates live holders and evicts on final drop.
    let prep1 = Preparation::new(Control::none(), 8 << 20).unwrap();
    let before1 = prep1.inner_used();
    let prep2 = Preparation::new(Control::none(), 8 << 20).unwrap();
    let before2 = prep2.inner_used();
    let first = policy.masked_controlled(&snap, &prep1).unwrap();
    assert_eq!(snap.counts.live_mask_count(), 1);
    assert_eq!(snap.counts.mask_entry_count(), 1);
    let weak_mask = Arc::downgrade(first.snapshot().mask.as_ref().unwrap());
    let second = policy.masked_controlled(&snap, &prep2).unwrap();
    assert!(first.same_snapshot_as(&second));
    assert_eq!(snap.counts.live_mask_count(), 1);
    drop(first);
    assert_eq!(prep1.inner_used(), before1);
    assert!(weak_mask.upgrade().is_some(), "second view still owns mask");
    drop(second);
    assert_eq!(prep2.inner_used(), before2);
    assert!(
        weak_mask.upgrade().is_none(),
        "mask must not survive on base snapshot after last PreparedView drops"
    );
    assert_eq!(snap.counts.live_mask_count(), 0);
    assert_eq!(snap.counts.mask_entry_count(), 0);

    // Strict Store::prepare_read never installs into CountCache::masks at all.
    let strict_prep = Preparation::new(Control::none(), 8 << 20).unwrap();
    let strict_before = strict_prep.inner_used();
    let strict_view = store.prepare_read(policy.clone(), &strict_prep).unwrap();
    assert_eq!(snap.counts.mask_entry_count(), 0);
    let strict_mask = Arc::downgrade(strict_view.snapshot().mask.as_ref().unwrap());
    drop(strict_view);
    assert_eq!(strict_prep.inner_used(), strict_before);
    assert!(strict_mask.upgrade().is_none());

    // Legacy GraphAccess::masked deduplicates live callers and evicts on drop.
    let m1 = policy.masked(&snap).unwrap();
    let m2 = policy.masked(&snap).unwrap();
    assert!(Arc::ptr_eq(&m1, &m2));
    let legacy_mask = Arc::downgrade(m1.mask.as_ref().unwrap());
    assert_eq!(snap.counts.live_mask_count(), 1);
    drop(m1);
    assert!(legacy_mask.upgrade().is_some());
    drop(m2);
    assert!(legacy_mask.upgrade().is_none());
    assert_eq!(snap.counts.live_mask_count(), 0);
    assert_eq!(snap.counts.mask_entry_count(), 0);

    // Mixed-ownership: legacy GraphAccess::masked cannot acquire a mask paid for by
    // masked_controlled, and dropping the controlled view drops its physical mask
    // immediately even while a legacy caller still holds its own mask.
    let mix_prep = Preparation::new(Control::none(), 8 << 20).unwrap();
    let mix_before = mix_prep.inner_used();
    let ctrl_view = policy.masked_controlled(&snap, &mix_prep).unwrap();
    let ctrl_weak = Arc::downgrade(ctrl_view.snapshot().mask.as_ref().unwrap());
    let leg_snap = policy.masked(&snap).unwrap();
    assert!(!ctrl_view.same_snapshot(&leg_snap));
    assert_ne!(ctrl_view.mask_id(), leg_snap.mask_id());
    assert_eq!(snap.counts.controlled_mask_entry_count(), 1);
    assert_eq!(snap.counts.legacy_mask_entry_count(), 1);
    drop(ctrl_view);
    assert_eq!(mix_prep.inner_used(), mix_before);
    assert!(
        ctrl_weak.upgrade().is_none(),
        "controlled mask must drop when PreparedView drops even if legacy mask is live"
    );
    assert_eq!(snap.counts.controlled_mask_entry_count(), 0);
    assert_eq!(snap.counts.legacy_mask_entry_count(), 1);
    drop(leg_snap);
    assert_eq!(snap.counts.legacy_mask_entry_count(), 0);

    // Warm hit failure (tight cap) releases the slot lock before failing so the
    // dead slot evicts cleanly when the last holder drops, and a subsequent cold
    // refill succeeds cleanly.
    let holder_prep = Preparation::new(Control::none(), 8 << 20).unwrap();
    let holder = policy.masked_controlled(&snap, &holder_prep).unwrap();
    let holder_weak = Arc::downgrade(holder.snapshot().mask.as_ref().unwrap());
    let tiny_prep = Preparation::new(Control::none(), 4096).unwrap();
    assert!(policy.masked_controlled(&snap, &tiny_prep).is_err());
    drop(holder);
    assert!(holder_weak.upgrade().is_none());
    assert_eq!(snap.counts.controlled_mask_entry_count(), 0);
    let refilled = policy.masked_controlled(&snap, &holder_prep).unwrap();
    assert_eq!(snap.counts.controlled_mask_entry_count(), 1);
    drop(refilled);
    assert_eq!(snap.counts.controlled_mask_entry_count(), 0);
}

#[test]
fn count_cache_visible_graphs_do_not_outlive_their_holders() {
    let store = crate::store::Store::in_memory(Default::default());
    crate::sparql::update::update(
        &store,
        "INSERT DATA { GRAPH <urn:g1> { <urn:s> <urn:p> 1 } GRAPH <urn:g2> { <urn:s> <urn:p> 2 } }",
        &Default::default(),
    )
    .unwrap();
    let snap = store.snapshot();
    let access = GraphAccess::graphs(
        Graphs::Only(GraphRule::new(["urn:g1"], &[])),
        Graphs::none(),
    );
    let first = access.visible_named(&snap).unwrap();
    assert_eq!(first.len(), 1);
    assert_eq!(snap.counts.live_view_count(), 1);
    let second = access.visible_named(&snap).unwrap();
    assert!(Arc::ptr_eq(&first, &second));
    let weak = Arc::downgrade(&first);
    drop(first);
    assert!(weak.upgrade().is_some());
    drop(second);
    assert!(
        weak.upgrade().is_none(),
        "VisibleGraphs must not stay strongly retained on base snapshot after holders drop"
    );
    assert_eq!(snap.counts.live_view_count(), 0);
    // Subsequent lookup prunes the dead entry before inserting the fresh one.
    let fresh = access.visible_named(&snap).unwrap();
    assert_eq!(snap.counts.view_entry_count(), 1);
    assert_eq!(snap.counts.live_view_count(), 1);
    drop(fresh);
    assert_eq!(snap.counts.live_view_count(), 0);
    assert!(snap.counts.view(&access.read_key()).is_none());
    assert_eq!(snap.counts.view_entry_count(), 0);
}

#[test]
fn write_reifiers_reserves_nothing_when_mask_touches_no_reifiers() {
    let tmp = tempfile::tempdir().unwrap();
    let store = crate::store::Store::open(tmp.path(), Default::default()).unwrap();
    let reifies = crate::reifiers::RDF_REIFIES;
    // Base quad in compacted generation.
    crate::sparql::update::update(
        &store,
        "INSERT DATA { GRAPH <urn:g> { <urn:b1> <urn:secret_base> <urn:v1> } }",
        &Default::default(),
    )
    .unwrap();
    store.compact().unwrap();
    // Delta holds both a visible reifier and an ordinary delta quad.
    crate::sparql::update::update(
        &store,
        &format!(
            "INSERT DATA {{ GRAPH <urn:g> {{\
                 <urn:c1> <{reifies}> <<( <urn:e1> <urn:p> <urn:o1> )>> .\
                 <urn:d1> <urn:secret_delta> <urn:v2> . }} }}"
        ),
        &Default::default(),
    )
    .unwrap();
    let snap = store.snapshot();
    assert!(!snap.delta.reifiers_ins.is_empty());

    let base_pred = snap.lookup_iri("urn:secret_base").unwrap();
    let delta_pred = snap.lookup_iri("urn:secret_delta").unwrap();
    let mut base_key = None;
    let mut delta_key = None;
    snap.for_each_quad(|q| {
        if q[1] == base_pred {
            base_key = Some(Perm::Spo.to_key(q));
        } else if q[1] == delta_pred {
            delta_key = Some(Perm::Spo.to_key(q));
        }
        Ok(())
    })
    .unwrap();
    let base_key = base_key.unwrap();
    let delta_key = delta_key.unwrap();

    // A tight 1 KiB preparation is far below `reifiers_ins.mutation_bound()` (~42 KiB),
    // yet hiding either a base quad or an ordinary delta quad must succeed with zero
    // reservations and leave `reifiers_ins` structurally shared with the source delta.
    assert!(1024 < snap.delta.reifiers_ins.mutation_bound());
    for (hidden_key, is_inserted) in [(base_key, false), (delta_key, true)] {
        let tight = Preparation::new(Control::none(), 1024).unwrap();
        let mut owned = tight.reserve(0).unwrap();
        let mut reifiers = snap.delta.reifiers_ins.clone();
        write_reifiers(
            &snap.generation,
            &mut reifiers,
            &[hidden_key],
            &[is_inserted],
            &tight,
            &mut owned,
        )
        .expect("mask touching no reifiers must not refuse under a tight cap");
        assert_eq!(owned.bytes(), 0);
        assert!(reifiers.same(&snap.delta.reifiers_ins));
    }

    // End-to-end mask hiding only the base quad leaves `reifiers_ins` untouched.
    let access = GraphAccess::with_triples(
        Graphs::All,
        Graphs::none(),
        TripleRules {
            rules: vec![Rule {
                protection: Arc::new(Protection {
                    name: "hide-base".into(),
                    predicates: Some(vec!["urn:secret_base".into()]),
                    classes: None,
                    subclasses: false,
                    graphs: None,
                    pattern: None,
                    prefixes: Default::default(),
                    hide_inferences: false,
                }),
                read: Graphs::none(),
                write: Graphs::none(),
            }],
            caller: Caller::default(),
            limits: Limits::default(),
        },
    );
    let prep = Preparation::new(Control::none(), 16 << 20).unwrap();
    let prepared = access.masked_controlled(&snap, &prep).unwrap();
    assert!(
        prepared
            .snapshot()
            .delta
            .reifiers_ins
            .same(&snap.delta.reifiers_ins),
        "hiding an unrelated base quad must not copy reifiers_ins"
    );
}

#[test]
fn pattern_syntax_is_admitted_before_parsing_and_released_on_every_exit() {
    let snap = crate::store::Store::in_memory(Default::default()).snapshot();
    let access = owned_by("alice");
    let rules = access.triples.as_ref().unwrap();
    let protection = &rules.rules[0].protection;
    // The generated text fits. Its VALUES syntax does not. A deliberately
    // invalid tail would give a syntax error if the parser ran first.
    let query = format!("VALUES ?s {{ {} }} INVALID", "<urn:x> ".repeat(2048));
    for (cap, syntax) in [(128 << 10, false), (64 << 20, true)] {
        let preparation = Preparation::new(Control::none(), cap).unwrap();
        let before = preparation.used();
        let result = passes(
            &snap,
            protection,
            &query,
            &rules.caller,
            &rules.limits,
            &preparation,
        );
        if syntax {
            assert!(matches!(result, Err(Error::Invalid(_))));
        } else {
            assert!(
                matches!(result, Err(Error::BudgetExceeded(b)) if b.kind == BudgetKind::Memory && b.requested == cap + 1)
            );
        }
        assert_eq!(preparation.used(), before);
    }

    let control = Control::none();
    let stop = control.cancel.clone();
    let preparation = Preparation::new(
        Control {
            progress: Progress::new(move |_, phase| {
                if phase == "planning protection pattern" {
                    stop.cancel();
                }
            }),
            ..control
        },
        8 << 20,
    )
    .unwrap();
    let before = preparation.used();
    assert!(matches!(
        passes(
            &snap,
            protection,
            "?s <urn:p> ?user",
            &rules.caller,
            &rules.limits,
            &preparation
        ),
        Err(Error::Cancelled)
    ));
    assert_eq!(preparation.used(), before);
}

#[test]
fn c29_protection_pattern_on_a_small_application_stack() {
    // A regression aborts the process on stack overflow. Isolate the probe.
    const PROBE: &str = "SPARKLES_C29_STACK_PROBE";
    if std::env::var_os(PROBE).is_none() {
        let result = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", std::thread::current().name().unwrap()])
            .env(PROBE, "1")
            .output()
            .unwrap();
        assert!(
            result.status.success() && String::from_utf8_lossy(&result.stdout).contains("1 passed"),
            "{} {}",
            String::from_utf8_lossy(&result.stdout),
            String::from_utf8_lossy(&result.stderr)
        );
        return;
    }
    let snap = crate::store::Store::in_memory(Default::default()).snapshot();
    let pattern = format!("FILTER({}true{})", "(".repeat(220), ")".repeat(220));
    std::thread::Builder::new()
        .stack_size(128 << 10)
        .spawn(move || {
            let access = owned_by("alice");
            let rules = access.triples.as_ref().unwrap();
            let prep = Preparation::new(Control::none(), 16 << 20).unwrap();
            assert!(matches!(
                passes(
                    &snap,
                    &rules.rules[0].protection,
                    &pattern,
                    &rules.caller,
                    &rules.limits,
                    &prep
                )
                .unwrap(),
                Pass::All
            ));
        })
        .unwrap()
        .join()
        .unwrap();
}

#[test]
fn c29_prefix_admission_leaves_room_for_wide_in_expression() {
    let snap = crate::store::Store::in_memory(Default::default()).snapshot();
    let access = owned_by("alice");
    let rules = access.triples.as_ref().unwrap();
    let mut protection = (*rules.rules[0].protection).clone();
    protection.prefixes.insert("ex".into(), "urn:".into());
    let list = (0..256)
        .map(|i| i.to_string())
        .collect::<Vec<_>>()
        .join(",");
    let pattern = format!("?s ex:p ?o FILTER(?o IN ({list}))");
    let pool = crate::sparql::pool::QueryPool::new(16 << 20);
    let prep =
        Preparation::with_grant(Control::none(), 16 << 20, Arc::new(pool.empty_grant())).unwrap();
    let before = prep.used();
    passes(
        &snap,
        &protection,
        &pattern,
        &rules.caller,
        &rules.limits,
        &prep,
    )
    .unwrap();
    assert_eq!(before, prep.used());
    assert!(prep.test_peak() < 12 << 20, "peak {}", prep.test_peak());
    drop(prep);
    assert_eq!(pool.granted(), 0);
}

#[test]
fn c29_registered_aggregate_backtracking_matches_legacy_pattern() {
    let snap = crate::store::Store::in_memory(Default::default()).snapshot();
    let access = owned_by("alice");
    let rules = access.triples.as_ref().unwrap();
    let mut protection = (*rules.rules[0].protection).clone();
    let pattern = format!(
        "{{ SELECT (<http://jena.apache.org/ARQ/function#var_pop>(STRLEN(STR(<urn:{}>))) AS ?variance) WHERE {{}} }}",
        "x".repeat(1024)
    );
    protection.pattern = Some(pattern.clone());
    let legacy =
        crate::access::triples::passes(&snap, &protection, &rules.caller, &rules.limits).unwrap();
    assert!(matches!(legacy, Passes::All));
    let prep = Preparation::new(Control::none(), 16 << 20).unwrap();
    let before = prep.used();
    let checked = passes(
        &snap,
        &protection,
        &pattern,
        &rules.caller,
        &rules.limits,
        &prep,
    )
    .unwrap();
    assert!(matches!(checked, Pass::All));
    assert_eq!(before, prep.used());
}
