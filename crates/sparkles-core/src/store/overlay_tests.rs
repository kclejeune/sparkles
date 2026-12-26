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
                let s = txn
                    .intern_key(&crate::id::iri_key(&format!("urn:more{i}")))
                    .unwrap();
                txn.insert([s, s, s, Id::DEFAULT_GRAPH]).unwrap();
                txn.check_storage().err()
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
