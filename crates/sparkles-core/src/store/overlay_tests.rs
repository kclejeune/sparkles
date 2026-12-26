use super::super::branch_tests::apply;
use super::*;
use crate::preview::{self, Preview};
use crate::sparql::update::update;
use std::collections::BTreeSet;

fn quads(snap: &Snapshot) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    snap.for_each_quad(|q| {
        out.insert(snap.quad_to_terms(q).unwrap().to_string());
        Ok(())
    })
    .unwrap();
    out
}

fn dry(limit: Option<u64>) -> WriteOptions {
    WriteOptions {
        dry_run: Some(DryRun {
            retain_states: true,
            state_max_memory: limit,
            ..Default::default()
        }),
        ..Default::default()
    }
}

fn preview_of(store: &Store, text: &str) -> Preview {
    preview::catch(update(store, text, &update_options(dry(None)))).unwrap()
}

fn update_options(write: WriteOptions) -> crate::sparql::QueryOptions {
    crate::sparql::QueryOptions {
        write,
        ..Default::default()
    }
}

fn run(store: &Store, text: &str) {
    update(store, text, &Default::default()).unwrap();
}

/// A store in memory, and a persistent one whose base index holds the first quads.
fn stores(n: usize) -> (tempfile::TempDir, Vec<Store>) {
    let dir = tempfile::tempdir().unwrap();
    let persistent = Store::open(&dir.path().join("db"), Default::default()).unwrap();
    let stores = vec![Store::in_memory(Default::default()), persistent];
    for (i, store) in stores.iter().enumerate() {
        let body: String = (0..n)
            .map(|k| format!("<urn:s{k}> <urn:p> <urn:o{}> . ", k % 7))
            .collect();
        run(store, &format!("INSERT DATA {{ {body} }}"));
        if i == 1 {
            store.compact_with(&Default::default()).unwrap();
        }
        run(store, "INSERT DATA { <urn:tail> <urn:p> \"tail\" }");
    }
    (dir, stores)
}

const CHANGE: &str = "DELETE DATA { <urn:s1> <urn:p> <urn:o1> . <urn:tail> <urn:p> \"tail\" } ;
    INSERT DATA { <urn:new> <urn:q> \"new\" . _:b <urn:p> <urn:s2> .
        <urn:r> <http://www.w3.org/1999/02/22-rdf-syntax-ns#reifies> <<( <urn:s2> <urn:p> _:b )>> .
        GRAPH <urn:g> { <urn:s3> <urn:q> 4 } }";

#[test]
fn a_detached_candidate_shares_the_index_and_equals_the_committed_state() {
    let (_dir, stores) = stores(50);
    for store in &stores {
        let base = store.snapshot();
        let states = preview_of(store, CHANGE).states.unwrap();
        let after = &states.after;
        assert!(Arc::ptr_eq(&states.before, &base));
        assert!(Arc::ptr_eq(&after.generation.vocab, &base.generation.vocab));
        assert_ne!(after.generation.uid, base.generation.uid);
        assert!(!after.cacheable && !store.holds_state(after));
        assert_eq!(after.commit, base.commit);
        assert_eq!(base.generation.dvocab.len(), base.dvocab_len);
        assert!(shares_ids(&states.before, after));

        // Later writes reuse the rolled-back ids for other terms.
        run(store, "INSERT DATA { <urn:other> <urn:other-p> \"other\" }");
        let expected = quads(after);
        assert!(expected.iter().any(|q| q.contains("urn:new")));
        assert!(!expected.iter().any(|q| q.contains("other")));
        run(store, "DELETE DATA { <urn:other> <urn:other-p> \"other\" }");
        run(store, CHANGE);
        assert_eq!(quads(&store.snapshot()).len(), expected.len());
        let reifies = after.lookup_iri("http://www.w3.org/1999/02/22-rdf-syntax-ns#reifies");
        assert!(reifies.is_some());
        store.compact_with(&Default::default()).unwrap();
        assert_eq!(quads(after), expected);
    }
}

#[test]
fn a_candidate_is_detached_after_the_writer_is_released() {
    let (_dir, stores) = stores(20);
    for store in &stores {
        // The hook would time out if the previewing transaction still held the writer.
        store.set_failpoint(
            "preview-detach",
            Some(Arc::new(|store: &Store| {
                let mut txn = store
                    .try_write_with(
                        CommitKind::Transaction,
                        WriteOptions {
                            no_wait: true,
                            ..Default::default()
                        },
                    )
                    .expect("the writer is free");
                let s = txn
                    .intern_key(&crate::id::iri_key("urn:meanwhile"))
                    .unwrap();
                txn.insert([s, s, s, Id::DEFAULT_GRAPH]).unwrap();
                txn.commit().unwrap();
            })),
        );
        let states = preview_of(store, CHANGE).states.unwrap();
        store.set_failpoint("preview-detach", None);
        assert!(
            quads(&store.snapshot())
                .iter()
                .any(|q| q.contains("meanwhile"))
        );
        let after = quads(&states.after);
        assert!(after.iter().any(|q| q.contains("urn:new")));
        assert!(!after.iter().any(|q| q.contains("meanwhile")));
    }
}

#[test]
fn the_work_under_the_writer_follows_the_change() {
    for n in [100, 5_000] {
        let (_dir, stores) = stores(n);
        for store in &stores {
            let mut txn = store.write_with(CommitKind::Transaction, dry(None));
            for i in 0..3 {
                let s = txn
                    .intern_key(&crate::id::iri_key(&format!("urn:own{i}")))
                    .unwrap();
                txn.insert([s, s, s, Id::DEFAULT_GRAPH]).unwrap();
            }
            let base = txn.base().clone();
            let pending = txn.pending_candidate(&DryRun::default());
            // All that is read under the writer: the transaction's own terms and quads,
            // whatever the size of the store. The delta and the index are shared.
            assert_eq!((pending.own.len(), pending.changes), (3, 3));
            assert!(Arc::ptr_eq(&pending.after.generation, &base.generation));
            drop(txn);
            let states = pending.detach(store).unwrap();
            assert_eq!(states.after.len(), base.len() + 3);
        }
    }
}

#[test]
fn a_detached_candidate_keeps_its_memory_limit_and_controls() {
    let (_dir, stores) = stores(50);
    for store in &stores {
        let head = store.head_commit().seq;
        let result = update(store, CHANGE, &update_options(dry(Some(256))));
        assert!(matches!(result, Err(Error::StorageFull(_))), "{result:?}");
        let cancel = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let flag = cancel.clone();
        store.set_failpoint(
            "preview-detach",
            Some(Arc::new(move |_: &Store| {
                flag.store(true, Ordering::Relaxed)
            })),
        );
        let write = WriteOptions {
            cancel: Some(cancel),
            ..dry(None)
        };
        let result = update(store, CHANGE, &update_options(write));
        store.set_failpoint("preview-detach", None);
        assert!(matches!(result, Err(Error::Cancelled)), "{result:?}");
        assert_eq!(store.head_commit().seq, head);
        run(store, "INSERT DATA { <urn:next> <urn:p> 1 }");
    }
}

fn graphs(snap: &Snapshot, names: &[&str]) -> Vec<Id> {
    names
        .iter()
        .filter_map(|n| match *n {
            "" => Some(Id::DEFAULT_GRAPH),
            n => snap.lookup_iri(n),
        })
        .collect()
}

fn overlay(store: &Store, from: &Arc<Snapshot>, to: &Arc<Snapshot>, names: &[&str]) -> Store {
    let (overlay, state) = store
        .overlay_change_with_parent(
            (from, &graphs(from, names)),
            (to, &graphs(to, names)),
            Default::default(),
            &Default::default(),
            None,
        )
        .unwrap();
    assert_eq!(quads(&state), quads(from));
    assert_eq!(state.commit, from.commit);
    let head = overlay.snapshot();
    assert!(Arc::ptr_eq(&head.generation, &state.generation));
    overlay
}

#[test]
fn an_overlay_holds_the_change_between_two_states_and_nothing_else() {
    let (_dir, stores) = stores(50);
    for store in &stores {
        let states = preview_of(store, CHANGE).states.unwrap();
        let all = overlay(store, &states.before, &states.after, &["", "urn:g"]);
        assert_eq!(quads(&all.snapshot()), quads(&states.after));
        // The default graph alone.
        let one = overlay(store, &states.before, &states.after, &[""]);
        let mut expected = quads(&states.after);
        expected.retain(|q| !q.ends_with("<urn:g>"));
        assert_eq!(quads(&one.snapshot()), expected);
        // The reverse direction, and a comparison of committed states of one generation.
        let back = overlay(store, &states.after, &states.before, &["", "urn:g"]);
        assert_eq!(quads(&back.snapshot()), quads(&states.before));
        let old = store.snapshot();
        run(store, CHANGE);
        let new = store.snapshot();
        let committed = overlay(store, &old, &new, &["", "urn:g"]);
        assert_eq!(quads(&committed.snapshot()), quads(&new));
        // Across generations the graphs are compared by their terms.
        store.compact_with(&Default::default()).unwrap();
        run(store, "INSERT DATA { <urn:late> <urn:p> \"late\" }");
        let rebuilt = store.snapshot();
        let across = overlay(store, &old, &rebuilt, &["", "urn:g"]);
        assert_eq!(quads(&across.snapshot()), quads(&rebuilt));
        assert_eq!(quads(&store.snapshot()), quads(&rebuilt));
    }
}

#[test]
fn an_overlay_does_not_confuse_ids_that_two_branches_gave_to_different_terms() {
    let main = Store::in_memory(Default::default());
    apply(&main, "+<urn:a> <urn:p> <urn:b> .");
    main.create_branch("work", &Default::default()).unwrap();
    let work = main.branch("work").unwrap();
    // Both branches intern one term at the same position of their vocabularies.
    apply(&main, "+<urn:only-main> <urn:p> <urn:b> .");
    apply(&work, "+<urn:only-work> <urn:p> <urn:b> .");
    let (a, b) = (main.snapshot(), work.snapshot());
    assert!(!shares_ids(&a, &b));
    let store = overlay(&main, &a, &b, &[""]);
    assert_eq!(quads(&store.snapshot()), quads(&b));
    let store = overlay(&main, &b, &a, &[""]);
    assert_eq!(quads(&store.snapshot()), quads(&a));
}

#[test]
fn an_overlay_charges_only_what_it_adds() {
    let (_dir, stores) = stores(5_000);
    for store in &stores {
        let states = preview_of(store, CHANGE).states.unwrap();
        let open = |limit| {
            store.overlay_change_with_parent(
                (&states.before, &graphs(&states.before, &[""])),
                (&states.after, &graphs(&states.after, &[""])),
                StoreOptions {
                    max_memory_bytes: Some(limit),
                    ..Default::default()
                },
                &Default::default(),
                None,
            )
        };
        // Less than the quads of the state take.
        assert!(delta_bytes(&store.snapshot().delta) == 0 || 1 << 20 < 5_000 * DELTA_QUAD_BYTES);
        let (overlay, _) = open(1 << 20).unwrap();
        let mut txn = overlay.write();
        let error = (0..10_000)
            .find_map(|i| {
                txn.intern_key(&crate::id::iri_key(&format!("urn:more{i}")))
                    .and_then(|s| txn.insert([s, s, s, Id::DEFAULT_GRAPH]))
                    .err()
            })
            .expect("the additions pass the limit");
        assert!(matches!(error, Error::StorageFull(_)));
        drop(txn);
        assert!(matches!(open(1 << 10), Err(Error::StorageFull(_))));
        let control = WriteOptions {
            cancel: Some(Arc::new(std::sync::atomic::AtomicBool::new(true))),
            ..Default::default()
        };
        let cancelled = store.overlay_change_with_parent(
            (&states.before, &[]),
            (&states.after, &[]),
            Default::default(),
            &control,
            None,
        );
        assert!(matches!(cancelled, Err(Error::Cancelled)));
    }
}

/// A persistent store whose quads are all in the base index, without delta terms.
fn compacted(n: usize) -> (tempfile::TempDir, Store) {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(&dir.path().join("db"), Default::default()).unwrap();
    let body: String = (0..n)
        .map(|k| format!("<urn:s{k}> <urn:p> <urn:o{}> . ", k % 7))
        .collect();
    run(&store, &format!("INSERT DATA {{ {body} }}"));
    store.compact_with(&Default::default()).unwrap();
    assert_eq!(store.snapshot().dvocab_len, 0);
    (dir, store)
}

#[test]
fn deletions_from_a_compacted_base_are_charged_to_an_overlay() {
    use crate::sparql::pool::QueryPool;
    let (_dir, store) = compacted(5_000);
    let states = preview_of(&store, "DELETE WHERE { ?s <urn:p> ?o }")
        .states
        .unwrap();
    assert_eq!(states.after.len(), 0);
    let open = |to: &Arc<Snapshot>, limit: Option<u64>, parent| {
        store.overlay_change_with_parent(
            (&states.before, &[Id::DEFAULT_GRAPH]),
            (to, &[Id::DEFAULT_GRAPH]),
            StoreOptions {
                max_memory_bytes: limit,
                ..Default::default()
            },
            &Default::default(),
            parent,
        )
    };
    // The seven orders of the tombstones hold at least their keys.
    let least = 5_000 * 7 * std::mem::size_of::<[u64; 4]>() as u64;
    let refused = open(&states.after, Some(least), None).map(|_| ());
    assert!(matches!(refused, Err(Error::StorageFull(_))), "{refused:?}");

    let pool = QueryPool::new(64 << 20);
    let (overlay, _) = open(&states.after, None, Some(pool.work_parent())).unwrap();
    assert_eq!(overlay.snapshot().len(), 0);
    let (nodes, _) = overlay.snapshot().delta.unshared_bytes(|| Ok(())).unwrap();
    assert!(pool.granted() >= nodes.max(least), "{}", pool.granted());
    drop(overlay);
    assert_eq!(pool.granted(), 0);
    let small = QueryPool::new(least);
    let refused = open(&states.after, None, Some(small.work_parent())).map(|_| ());
    assert!(
        matches!(refused, Err(Error::BudgetExceeded(_))),
        "{refused:?}"
    );
    assert_eq!(small.granted(), 0);

    // Later transactions of the overlay, such as a run's, are charged alike.
    let (overlay, state) = open(&states.before, Some(least), None).unwrap();
    let mut quads = Vec::new();
    state
        .for_each_quad(|q| {
            quads.push(*q);
            Ok(())
        })
        .unwrap();
    let mut txn = overlay.write();
    let refused = quads.into_iter().find_map(|q| txn.delete(q).err());
    assert!(
        matches!(refused, Some(Error::StorageFull(_))),
        "{refused:?}"
    );
}

#[test]
fn an_overlay_copies_shared_delta_nodes_on_its_own_account() {
    use crate::sparql::pool::QueryPool;
    let (_dir, stores) = stores(5_000);
    // The quads of the store in memory are all in its delta, which the overlay shares.
    let store = &stores[0];
    let states = preview_of(store, "DELETE WHERE { ?s <urn:p> <urn:o1> }")
        .states
        .unwrap();
    let pool = QueryPool::new(64 << 20);
    let (overlay, _) = store
        .overlay_change_with_parent(
            (&states.before, &[Id::DEFAULT_GRAPH]),
            (&states.after, &[Id::DEFAULT_GRAPH]),
            Default::default(),
            &Default::default(),
            Some(pool.work_parent()),
        )
        .unwrap();
    // The nodes that the deletions copied come on top of what the changes take.
    let own = overlay
        .overlay
        .as_ref()
        .unwrap()
        .own
        .load(Ordering::Relaxed);
    let deleted = 5_001 - overlay.snapshot().len();
    assert!(deleted > 700 && own > deleted * CHANGE_BYTES, "{own}");
    let (nodes, _) = overlay.snapshot().delta.unshared_bytes(|| Ok(())).unwrap();
    assert!(own - deleted * CHANGE_BYTES >= nodes);
    assert!(pool.granted() >= own);
}

#[test]
fn an_overlay_reads_through_the_cache_of_its_first_state() {
    let (_dir, store) = compacted(5_000);
    let states = preview_of(&store, "DELETE DATA { <urn:s1> <urn:p> <urn:o1> }")
        .states
        .unwrap();
    let (overlay, _) = store
        .overlay_change_with_parent(
            (&states.before, &[Id::DEFAULT_GRAPH]),
            (&states.after, &[Id::DEFAULT_GRAPH]),
            Default::default(),
            &Default::default(),
            None,
        )
        .unwrap();
    let count = |snapshot: &Snapshot| {
        let mut n = 0;
        snapshot
            .scan(crate::index::Perm::Pso, &[], |chunk| {
                n += match chunk {
                    Chunk::Block(_, s, e) => e - s,
                    Chunk::Row(_) => 1,
                };
                Ok(true)
            })
            .unwrap();
        n
    };
    let before = store.cache().entries();
    assert_eq!(count(&overlay.snapshot()), 4_999);
    assert_eq!(count(&overlay.write().view()), 4_999);
    assert_eq!(store.cache().entries(), before);
    assert_eq!(overlay.options().cache_bytes, 0);
    // The same scan of the first state does fill its cache, which the overlay then reads.
    assert_eq!(count(&states.before), 5_000);
    let filled = store.cache().entries();
    assert!(filled > before);
    let hits = overlay.cache().hits();
    assert_eq!(count(&overlay.snapshot()), 4_999);
    assert!(overlay.cache().hits() > hits);
    assert_eq!(store.cache().entries(), filled);
}

#[test]
fn cancelling_a_preview_without_delta_terms_stops_its_detachment() {
    let (_dir, store) = compacted(50);
    let cancel = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let flag = cancel.clone();
    store.set_failpoint(
        "preview-detach",
        Some(Arc::new(move |_: &Store| {
            flag.store(true, Ordering::Relaxed)
        })),
    );
    let write = WriteOptions {
        cancel: Some(cancel),
        ..dry(None)
    };
    let result = update(
        &store,
        "DELETE DATA { <urn:s1> <urn:p> <urn:o1> }",
        &update_options(write),
    );
    store.set_failpoint("preview-detach", None);
    assert!(matches!(result, Err(Error::Cancelled)), "{result:?}");
    assert_eq!(store.snapshot().len(), 50);
}

#[test]
fn a_new_term_is_charged_with_the_growth_of_a_full_vocabulary() {
    use crate::sparql::pool::QueryPool;
    const TERMS: usize = 10_000;
    // Without a bulk load every term stays in the delta vocabulary.
    let store = Store::in_memory(StoreOptions {
        bulk_threshold: u64::MAX,
        ..Default::default()
    });
    let body: String = (0..TERMS)
        .map(|k| format!("<urn:s{k}> <urn:p> <urn:o> . "))
        .collect();
    run(&store, &format!("INSERT DATA {{ {body} }}"));
    let state = store.snapshot();
    assert!(state.dvocab_len >= TERMS as u64);
    let fork = state
        .generation
        .dvocab
        .fork_with_tail_bytes(state.dvocab_len, &[]);
    let open = |limit: Option<u64>, parent| {
        store
            .overlay_change_with_parent(
                (&state, &[Id::DEFAULT_GRAPH]),
                (&state, &[Id::DEFAULT_GRAPH]),
                StoreOptions {
                    max_memory_bytes: limit,
                    ..Default::default()
                },
                &Default::default(),
                parent,
            )
            .unwrap()
            .0
    };
    let key = crate::id::iri_key("urn:one-more");
    // The copy is exact, so the next pointer moves the vector to one of twice the size.
    let grown = 2 * TERMS as u64 * std::mem::size_of::<Arc<[u8]>>() as u64;
    let tight = open(Some(fork + (48 << 10)), None);
    let refused = tight.write().intern_key(&key);
    assert!(matches!(refused, Err(Error::StorageFull(_))), "{refused:?}");
    let roomy = open(Some(fork + 2 * grown + (48 << 10)), None);
    roomy.write().intern_key(&key).unwrap();

    let pool = QueryPool::new(64 << 20);
    let charged = open(None, Some(pool.work_parent()));
    charged.write().intern_key(&key).unwrap();
    assert!(pool.granted() >= fork + grown, "{}", pool.granted());
}

#[test]
fn compared_rows_are_charged_beside_the_changes_of_earlier_graphs() {
    const QUADS: u64 = 1_000;
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(&dir.path().join("db"), Default::default()).unwrap();
    let body: String = (0..QUADS)
        .map(|k| format!("<urn:s{k}> <urn:p> <urn:o> . "))
        .collect();
    // The first state has every term already, so the overlay's vocabulary does not grow.
    run(
        &store,
        &format!("INSERT DATA {{ {body} <urn:g1> <urn:p> <urn:g2> }}"),
    );
    let old = store.snapshot();
    run(
        &store,
        &format!("INSERT DATA {{ GRAPH <urn:g1> {{ {body} }} GRAPH <urn:g2> {{ {body} }} }}"),
    );
    store.compact_with(&Default::default()).unwrap();
    let new = store.snapshot();
    assert!(!shares_ids(&old, &new));
    let graphs =
        |state: &Snapshot| ["urn:g1", "urn:g2"].map(|name| state.lookup_iri(name).unwrap());
    let open = |limit: Option<u64>| {
        store.overlay_change_with_parent(
            (&old, &graphs(&old)),
            (&new, &graphs(&new)),
            StoreOptions {
                max_memory_bytes: limit,
                ..Default::default()
            },
            &Default::default(),
            None,
        )
    };
    let (overlay, _) = open(None).unwrap();
    assert_eq!(overlay.snapshot().len(), 3 * QUADS + 1);
    let account = overlay.overlay.as_ref().unwrap();
    let changes = account.own.load(Ordering::Relaxed);
    assert_eq!(account.staged.load(Ordering::Relaxed), 0);
    let fork = old
        .generation
        .dvocab
        .fork_with_tail_bytes(old.dvocab_len, &[]);
    // Each staged row takes more than 256 bytes. The rows of the second graph alone, or
    // the changes of both graphs alone, fit a limit that has 100 bytes for each row
    // beyond the changes. Both together do not.
    let limit = fork + (16 << 10) + changes + 100 * QUADS;
    let refused = open(Some(limit)).map(|_| ());
    assert!(matches!(refused, Err(Error::StorageFull(_))), "{refused:?}");
    open(Some(limit + 2_000 * QUADS)).unwrap();
}

#[test]
fn a_preview_is_charged_with_the_nodes_of_its_changes() {
    let (_dir, store) = compacted(50);
    let text = "DELETE DATA { <urn:s1> <urn:p> <urn:o1> }";
    // One deletion takes a leaf with room for 65 keys in each of the seven orders.
    let refused = update(&store, text, &update_options(dry(Some(1 << 10))));
    assert!(matches!(refused, Err(Error::StorageFull(_))), "{refused:?}");
    let allowed = update(&store, text, &update_options(dry(Some(64 << 10))));
    let states = preview::catch(allowed).unwrap().states.unwrap();
    let (before, after) = (&states.before.delta, &states.after.delta);
    let nodes = after.bytes_beside(before, || Ok(())).unwrap();
    assert!(nodes > 8 << 10, "{nodes}");

    // Nodes count by the state they were changed from, whatever else holds them.
    let held = after.clone();
    assert_eq!(after.bytes_beside(before, || Ok(())).unwrap(), nodes);
    assert_eq!(after.bytes_beside(&held, || Ok(())).unwrap(), 0);
    assert_eq!(after.unshared_bytes(|| Ok(())).unwrap().0, 0);
}
