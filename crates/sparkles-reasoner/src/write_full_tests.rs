//! Tests for `write_full`'s empty-`old` fast path and conditional early `d.graph` release.
use super::*;
use oxrdf::{Literal, NamedNode, Term};
use sparkles_core::io::{RdfFormat, Source};
use sparkles_core::store::{Chunk, Store, StoreOptions};
use std::collections::BTreeSet;
use std::sync::atomic::AtomicBool;

fn inferred_triples(store: &Store) -> BTreeSet<(String, String, String)> {
    let snap = store.snapshot();
    let Some(g) = snap.lookup_iri(INFERRED_GRAPH) else {
        return BTreeSet::new();
    };
    let mut out = BTreeSet::new();
    snap.scan(Perm::Gspo, &[g.0], |c| {
        let mut record = |s: Id, p: Id, o: Id| {
            let st = snap.term(s).unwrap().to_string();
            let pt = snap.term(p).unwrap().to_string();
            let ot = snap.term(o).unwrap().to_string();
            out.insert((st, pt, ot));
        };
        match c {
            Chunk::Block(b, s, e) => {
                for i in s..e {
                    record(Id(b.cols[1][i]), Id(b.cols[2][i]), Id(b.cols[3][i]));
                }
            }
            Chunk::Row(k) => record(Id(k[1]), Id(k[2]), Id(k[3])),
        }
        Ok(true)
    })
    .unwrap();
    out
}

fn inferred_count_raw(store: &Store) -> usize {
    let snap = store.snapshot();
    let Some(g) = snap.lookup_iri(INFERRED_GRAPH) else {
        return 0;
    };
    snap.count(Perm::Gspo, &[g.0]).unwrap() as usize
}

#[test]
fn write_full_empty_preexisting_and_emptied_inferred_graph() {
    let store = Store::in_memory(StoreOptions::default());
    let rules = Profile::Rules(
        "[valid: (?s <urn:p> ?o) -> (?s <urn:derived> ?o), (?s <urn:freshPred> <urn:freshObj>)]
         [gen: (?s <urn:lit> ?l) -> (?l <urn:genPred> ?s)]"
            .into(),
    );
    let opts = ReasonOptions {
        threads: Some(1),
        ..Default::default()
    };

    // 1. Empty inferred graph (`old_graph == None`, `old_count == 0`) with valid + generalized + local terms.
    store
        .load(&[Source::from_bytes(
            b"<urn:a> <urn:p> <urn:b> .\n<urn:a> <urn:lit> \"hello\" .".to_vec(),
            RdfFormat::Turtle,
            None,
        )])
        .unwrap();
    let r1 = materialize(&store, &rules, &opts).unwrap();
    assert_eq!(r1.inferred, 2);
    assert_eq!(r1.inferred_added, 2);
    assert_eq!(r1.inferred_removed, 0);
    assert_eq!(inferred_count_raw(&store), 2);
    assert!(
        r1.warnings
            .iter()
            .any(|w| w.contains("1 derived generalized triples")),
        "expected generalized triple warning, got {:?}",
        r1.warnings
    );
    let t1 = inferred_triples(&store);
    assert!(t1.contains(&("<urn:a>".into(), "<urn:derived>".into(), "<urn:b>".into())));
    assert!(t1.contains(&(
        "<urn:a>".into(),
        "<urn:freshPred>".into(),
        "<urn:freshObj>".into()
    )));

    // 2. Pre-existing inferred graph (`old_count > 0` diffing path): replace `<urn:a> <urn:p> <urn:b>`
    //    with `<urn:a> <urn:p> <urn:c>` so `<urn:a> <urn:freshPred> <urn:freshObj>` stays,
    //    `<urn:a> <urn:derived> <urn:b>` is removed, and `<urn:a> <urn:derived> <urn:c>` is added.
    {
        let mut txn = store.write();
        let a = txn
            .intern(&Term::NamedNode(NamedNode::new_unchecked("urn:a")))
            .unwrap();
        let p = txn
            .intern(&Term::NamedNode(NamedNode::new_unchecked("urn:p")))
            .unwrap();
        let b = txn
            .intern(&Term::NamedNode(NamedNode::new_unchecked("urn:b")))
            .unwrap();
        let c = txn
            .intern(&Term::NamedNode(NamedNode::new_unchecked("urn:c")))
            .unwrap();
        txn.delete([a, p, b, Id::DEFAULT_GRAPH]).unwrap();
        txn.insert([a, p, c, Id::DEFAULT_GRAPH]).unwrap();
        txn.commit().unwrap();
    }
    let r2 = materialize(&store, &rules, &opts).unwrap();
    assert_eq!(r2.inferred, 2);
    assert_eq!(r2.inferred_added, 1);
    assert_eq!(r2.inferred_removed, 1);
    assert_eq!(inferred_count_raw(&store), 2);
    let t2 = inferred_triples(&store);
    assert!(t2.contains(&("<urn:a>".into(), "<urn:derived>".into(), "<urn:c>".into())));
    assert!(t2.contains(&(
        "<urn:a>".into(),
        "<urn:freshPred>".into(),
        "<urn:freshObj>".into()
    )));

    // 3. Emptied inferred graph (`old_count > 0 -> 0`): delete all base triples.
    {
        let mut txn = store.write();
        let a = txn
            .intern(&Term::NamedNode(NamedNode::new_unchecked("urn:a")))
            .unwrap();
        let p = txn
            .intern(&Term::NamedNode(NamedNode::new_unchecked("urn:p")))
            .unwrap();
        let c = txn
            .intern(&Term::NamedNode(NamedNode::new_unchecked("urn:c")))
            .unwrap();
        let lit_p = txn
            .intern(&Term::NamedNode(NamedNode::new_unchecked("urn:lit")))
            .unwrap();
        let hello = txn
            .intern(&Term::Literal(Literal::new_simple_literal("hello")))
            .unwrap();
        txn.delete([a, p, c, Id::DEFAULT_GRAPH]).unwrap();
        txn.delete([a, lit_p, hello, Id::DEFAULT_GRAPH]).unwrap();
        txn.commit().unwrap();
    }
    let r3 = materialize(&store, &rules, &opts).unwrap();
    assert_eq!(r3.inferred, 0);
    assert_eq!(r3.inferred_added, 0);
    assert_eq!(r3.inferred_removed, 2);
    assert_eq!(inferred_count_raw(&store), 0);
    assert!(
        store.snapshot().lookup_iri(INFERRED_GRAPH).is_some(),
        "inferred graph IRI remains interned after emptying"
    );

    // 4. Re-materialize after emptying (`old_graph == Some(_)`, `old_count == 0`, fast path).
    store
        .load(&[Source::from_bytes(
            b"<urn:x> <urn:p> <urn:y> .".to_vec(),
            RdfFormat::Turtle,
            None,
        )])
        .unwrap();
    let r4 = materialize(&store, &rules, &opts).unwrap();
    assert_eq!(r4.inferred, 2);
    assert_eq!(r4.inferred_added, 2);
    assert_eq!(r4.inferred_removed, 0);
    assert_eq!(inferred_count_raw(&store), 2);
    let t4 = inferred_triples(&store);
    assert!(t4.contains(&("<urn:x>".into(), "<urn:derived>".into(), "<urn:y>".into())));
    assert!(t4.contains(&(
        "<urn:x>".into(),
        "<urn:freshPred>".into(),
        "<urn:freshObj>".into()
    )));
}

#[test]
fn write_full_compressed_same_as_empty_preexisting_and_limit_rollback() {
    let ttl = b"
        @prefix owl: <http://www.w3.org/2002/07/owl#> .
        <urn:a> owl:sameAs <urn:b> .
        <urn:b> owl:sameAs <urn:c> .
        <urn:a> <urn:p> <urn:o1> .
        <urn:b> <urn:q> <urn:o2> .
    ";
    let opts = ReasonOptions {
        threads: Some(1),
        ..Default::default()
    };

    // 1. Empty-`old` fast path with compressed `owl:sameAs` expansion.
    let store = Store::in_memory(StoreOptions::default());
    store
        .load(&[Source::from_bytes(ttl.to_vec(), RdfFormat::Turtle, None)])
        .unwrap();
    let r1 = materialize(&store, &Profile::OwlRl, &opts).unwrap();
    let raw1 = inferred_count_raw(&store);
    let unique1 = inferred_triples(&store);
    assert_eq!(
        r1.inferred as usize, raw1,
        "report.inferred must match stored inferred count"
    );
    assert_eq!(
        unique1.len(),
        raw1,
        "compressed sameAs expansion must not emit duplicate triples"
    );
    assert_eq!(r1.inferred_added, r1.inferred);
    assert_eq!(r1.inferred_removed, 0);
    assert!(unique1.contains(&("<urn:c>".into(), "<urn:p>".into(), "<urn:o1>".into())));
    assert!(unique1.contains(&("<urn:a>".into(), "<urn:q>".into(), "<urn:o2>".into())));
    assert!(unique1.contains(&(
        "<urn:a>".into(),
        "<http://www.w3.org/2002/07/owl#sameAs>".into(),
        "<urn:c>".into(),
    )));

    // 2. Pre-existing inferred graph (`old_count > 0`) with expanded equivalence class.
    store
        .load(&[Source::from_bytes(
            b"@prefix owl: <http://www.w3.org/2002/07/owl#> .\n<urn:c> owl:sameAs <urn:d> ."
                .to_vec(),
            RdfFormat::Turtle,
            None,
        )])
        .unwrap();
    let r2 = materialize(&store, &Profile::OwlRl, &opts).unwrap();
    let raw2 = inferred_count_raw(&store);
    let unique2 = inferred_triples(&store);
    assert_eq!(r2.inferred as usize, raw2);
    assert_eq!(unique2.len(), raw2);
    assert!(r2.inferred_added > 0);
    assert_eq!(r2.inferred_removed, 0);
    assert!(unique2.contains(&("<urn:d>".into(), "<urn:p>".into(), "<urn:o1>".into())));

    // 3. `max_inferred` limit exceeded on empty-`old` compressed `sameAs` expansion rolls back cleanly.
    let limited_store = Store::in_memory(StoreOptions::default());
    limited_store
        .load(&[Source::from_bytes(ttl.to_vec(), RdfFormat::Turtle, None)])
        .unwrap();
    let limited_opts = ReasonOptions {
        threads: Some(1),
        max_inferred: 2,
        ..Default::default()
    };
    let err = materialize(&limited_store, &Profile::OwlRl, &limited_opts)
        .expect_err("compressed sameAs expansion exceeding max_inferred must fail");
    assert!(
        err.downcast_ref::<InferredLimitExceeded>().is_some(),
        "expected InferredLimitExceeded, got {err:#}"
    );
    assert_eq!(
        inferred_count_raw(&limited_store),
        0,
        "failed write_full must leave the inferred graph empty"
    );
    assert!(
        limited_store
            .snapshot()
            .lookup_iri(INFERRED_GRAPH)
            .is_none(),
        "failed empty-old expansion must not leave an orphan INFERRED_GRAPH IRI in the vocabulary"
    );
}

#[test]
fn write_full_local_bnode_constant_collision_deduplicates() {
    let store = Store::in_memory(StoreOptions::default());
    store
        .load(&[Source::from_bytes(
            b"<urn:a> <urn:p> <urn:o> .".to_vec(),
            RdfFormat::Turtle,
            None,
        )])
        .unwrap();
    // On an empty store, `_:b0` parses to store bnode 0 while the first `makeSkolem`
    // local blank node also translates via `txn.new_bnode()` to store bnode 0.
    // `write_full` must fall back to post-translation deduplication so counts and stored
    // triples agree exactly.
    let rules = Profile::Rules(
        "[collide: (?s <urn:p> ?o), makeSkolem(?b, ?s) -> (_:b0 <urn:q> ?o), (?b <urn:q> ?o)]"
            .into(),
    );
    let opts = ReasonOptions {
        threads: Some(1),
        ..Default::default()
    };
    let report = materialize(&store, &rules, &opts).unwrap();
    let raw = inferred_count_raw(&store);
    let unique = inferred_triples(&store);
    assert_eq!(report.inferred, 1);
    assert_eq!(report.inferred_added, 1);
    assert_eq!(report.inferred_removed, 0);
    assert_eq!(raw, 1);
    assert_eq!(unique.len(), 1);
}

#[test]
fn write_full_empty_old_cancellation_rolls_back() {
    let store = Store::in_memory(StoreOptions::default());
    store
        .load(&[Source::from_bytes(
            b"<urn:a> <urn:p> <urn:b> .".to_vec(),
            RdfFormat::Turtle,
            None,
        )])
        .unwrap();
    let cancel = Arc::new(AtomicBool::new(true));
    let opts = ReasonOptions {
        threads: Some(1),
        cancel: Some(cancel),
        ..Default::default()
    };
    let err = materialize(
        &store,
        &Profile::Rules("[r: (?s <urn:p> ?o) -> (?s <urn:q> ?o)]".into()),
        &opts,
    )
    .expect_err("cancelled run must fail");
    assert!(err.to_string().contains("reasoning cancelled"), "{err:#}");
    assert_eq!(inferred_count_raw(&store), 0);
}

#[test]
fn early_graph_release_respects_retention_witnesses_and_ineligible_paths() {
    let store = Store::in_memory(StoreOptions::default());
    store
        .load(&[Source::from_bytes(
            b"<urn:a> <urn:p> <urn:b> .\n<urn:b> <urn:p> <urn:c> .\n<urn:c> <urn:p> <urn:d> ."
                .to_vec(),
            RdfFormat::Turtle,
            None,
        )])
        .unwrap();
    let profile = Profile::Rules("[r: (?s <urn:p> ?o) -> (?s <urn:q> ?o)]".into());
    let snap = store.snapshot();

    // Helper to build a `Derivation` with live facts charged to a tracked `Budget`.
    let make_derived = || {
        let budget = Budget::new(Some(8 << 20));
        let terms = Terms::new_in(snap.clone(), &budget).unwrap();
        let base = facts::Base::new(snap.clone(), &[Id::DEFAULT_GRAPH]).unwrap();
        let mut graph = graph::Graph::with_base_in(Arc::new(base), &budget).unwrap();
        let rows: Vec<[u64; 3]> = (0..128u64).map(|i| [1000 + i, 2000, 3000 + i]).collect();
        graph.try_add_batch(rows).unwrap();
        let d = Derivation {
            graph,
            terms,
            rules: 1,
            iterations: 1,
            warnings: WorkingWarnings::new(&budget),
            defaults: None,
            base_scans: 0,
            threads: 1,
            relation_part: None,
            budget: budget.clone(),
        };
        (d, budget)
    };

    // 1. No cache: `maybe_release_derived_graph` drops `d.graph` and keeps `TermsOnly`.
    {
        let (d, budget) = make_derived();
        let used_with_graph = budget.used();
        let mut state = Some(ClosureState::Derived(d));
        assert!(maybe_release_derived_graph(&mut state, None));
        assert!(matches!(state, Some(ClosureState::TermsOnly(_))));
        assert!(
            budget.used() < used_with_graph,
            "dropping d.graph must immediately release its memory charge ({} < {})",
            budget.used(),
            used_with_graph
        );
        let cache = Cache::default();
        assert!(state.unwrap().for_cache(&cache, None).is_none());
    }

    // 2. Cache present (even with a small pre-commit limit): `maybe_release_derived_graph`
    //    must NOT drop `d.graph`, because `Cache::set_max_triples` can raise the limit
    //    before post-commit retention.
    {
        let (d, _budget) = make_derived();
        let small_cache = Cache::new(10);
        let mut state = Some(ClosureState::Derived(d));
        assert!(!maybe_release_derived_graph(&mut state, Some(&small_cache)));
        assert!(matches!(state, Some(ClosureState::Derived(_))));
    }

    // 3. Cache limit sufficient: `maybe_release_derived_graph` keeps `ClosureState::Derived`.
    {
        let (d, _budget) = make_derived();
        let big_cache = Cache::new(1024);
        let mut state = Some(ClosureState::Derived(d));
        assert!(!maybe_release_derived_graph(&mut state, Some(&big_cache)));
        assert!(matches!(state, Some(ClosureState::Derived(_))));
    }

    // 4. End-to-end with closure retention enabled: closure is kept and subsequent run is incremental.
    {
        let cache = Cache::default();
        let opts = ReasonOptions {
            threads: Some(1),
            ..Default::default()
        };
        let r1 = materialize_incremental(
            &store,
            &profile,
            &Extras::default(),
            Incremental {
                since: None,
                cache: Some(&cache),
            },
            &opts,
        )
        .unwrap();
        assert_eq!(r1.inferred, 3);
        assert!(
            cache.kept().is_some(),
            "eligible closure must be retained in cache"
        );

        let since = r1.receipt.as_ref().unwrap().commit.seq;
        store
            .load(&[Source::from_bytes(
                b"<urn:d> <urn:p> <urn:e> .".to_vec(),
                RdfFormat::Turtle,
                None,
            )])
            .unwrap();
        let r2 = materialize_incremental(
            &store,
            &profile,
            &Extras::default(),
            Incremental {
                since: Some(since),
                cache: Some(&cache),
            },
            &opts,
        )
        .unwrap();
        assert_eq!(r2.method, Method::Incremental);
        assert_eq!(r2.inferred, 4);
    }

    // 5. End-to-end with witnesses enabled: witnesses report is populated and closure retained.
    {
        let wstore = Store::in_memory(StoreOptions::default());
        wstore
            .load(&[Source::from_bytes(
                b"<urn:a> <urn:p> <urn:b> .".to_vec(),
                RdfFormat::Turtle,
                None,
            )])
            .unwrap();
        let cache = Cache::default();
        let opts = ReasonOptions {
            threads: Some(1),
            witnesses: Some(4),
            ..Default::default()
        };
        let r = materialize_incremental(
            &wstore,
            &profile,
            &Extras::default(),
            Incremental {
                since: None,
                cache: Some(&cache),
            },
            &opts,
        )
        .unwrap();
        assert_eq!(r.inferred, 1);
        assert!(r.witnesses.is_some(), "witnesses report must be populated");
        assert!(
            cache.kept().is_some(),
            "closure with witnesses must remain cached when eligible"
        );
    }

    // 6. End-to-end with cache limit too small: commits and reports cleanly without retaining.
    {
        let small_store = Store::in_memory(StoreOptions::default());
        small_store
            .load(&[Source::from_bytes(
                b"<urn:a> <urn:p> <urn:b> .\n<urn:b> <urn:p> <urn:c> .".to_vec(),
                RdfFormat::Turtle,
                None,
            )])
            .unwrap();
        let small_cache = Cache::new(1);
        let opts = ReasonOptions {
            threads: Some(1),
            ..Default::default()
        };
        let r = materialize_incremental(
            &small_store,
            &profile,
            &Extras::default(),
            Incremental {
                since: None,
                cache: Some(&small_cache),
            },
            &opts,
        )
        .unwrap();
        assert_eq!(r.inferred, 2);
        assert_eq!(inferred_count_raw(&small_store), 2);
        assert!(
            small_cache.kept().is_none(),
            "oversized closure must not be retained in cache"
        );
    }

    // 7. End-to-end: raising `Cache::set_max_triples` during commit still retains the closure
    //    because `d.graph` was not prematurely released before commit.
    {
        let grow_store = Store::in_memory(StoreOptions::default());
        grow_store
            .load(&[Source::from_bytes(
                b"<urn:a> <urn:p> <urn:b> .\n<urn:b> <urn:p> <urn:c> .".to_vec(),
                RdfFormat::Turtle,
                None,
            )])
            .unwrap();
        let cache = Arc::new(Cache::new(1));
        let cache_for_hook = cache.clone();
        struct HookReset;
        impl Drop for HookReset {
            fn drop(&mut self) {
                test_set_post_commit_hook(None);
            }
        }
        let _reset = HookReset;
        test_set_post_commit_hook(Some(Arc::new(move || {
            cache_for_hook.set_max_triples(1024);
        })));
        let opts = ReasonOptions {
            threads: Some(1),
            ..Default::default()
        };
        let r = materialize_incremental(
            &grow_store,
            &profile,
            &Extras::default(),
            Incremental {
                since: None,
                cache: Some(&cache),
            },
            &opts,
        )
        .unwrap();
        assert_eq!(r.inferred, 2);
        assert!(
            cache.kept().is_some(),
            "closure must be retained when cache limit is raised before post-commit retention"
        );
    }
}

#[test]
fn write_full_bulk_replace_non_empty_noop_partial_and_emptied() {
    let store = Store::in_memory(StoreOptions {
        bulk_threshold: 1,
        ..Default::default()
    });
    let rules = Profile::Rules(
        "[valid: (?s <urn:p> ?o) -> (?s <urn:derived> ?o), (?s <urn:freshPred> <urn:freshObj>)]"
            .into(),
    );
    let opts = ReasonOptions {
        threads: Some(1),
        ..Default::default()
    };

    // 1. Empty-old bulk insert (`old_count == 0`, > bulk_threshold).
    store
        .load(&[Source::from_bytes(
            b"<urn:a> <urn:p> <urn:b> .\n<urn:a> <urn:p> <urn:b2> .".to_vec(),
            RdfFormat::Turtle,
            None,
        )])
        .unwrap();
    let r1 = materialize(&store, &rules, &opts).unwrap();
    assert_eq!(r1.inferred, 3);
    assert_eq!(r1.inferred_added, 3);
    assert_eq!(r1.inferred_removed, 0);
    assert!(r1.receipt.as_ref().unwrap().committed);
    let gen1 = store.snapshot().generation.uid;

    // 2. Unchanged non-empty re-materialization: streaming merge-scan sees 0 added & 0 removed,
    //    skipping bulk rebuild completely (`committed == false`, same generation).
    let r_noop = materialize(&store, &rules, &opts).unwrap();
    assert_eq!(r_noop.inferred, 3);
    assert_eq!(r_noop.inferred_added, 0);
    assert_eq!(r_noop.inferred_removed, 0);
    assert!(!r_noop.receipt.as_ref().unwrap().committed);
    assert_eq!(store.snapshot().generation.uid, gen1);

    // 3. Partial non-empty bulk replacement: replace `<urn:a> <urn:p> <urn:b>` with `<urn:a> <urn:p> <urn:c>`.
    {
        let mut txn = store.write();
        let a = txn
            .intern(&Term::NamedNode(NamedNode::new_unchecked("urn:a")))
            .unwrap();
        let p = txn
            .intern(&Term::NamedNode(NamedNode::new_unchecked("urn:p")))
            .unwrap();
        let b = txn
            .intern(&Term::NamedNode(NamedNode::new_unchecked("urn:b")))
            .unwrap();
        let c = txn
            .intern(&Term::NamedNode(NamedNode::new_unchecked("urn:c")))
            .unwrap();
        txn.delete([a, p, b, Id::DEFAULT_GRAPH]).unwrap();
        txn.insert([a, p, c, Id::DEFAULT_GRAPH]).unwrap();
        txn.commit().unwrap();
    }
    let gen_before_r2 = store.snapshot().generation.uid;
    let r2 = materialize(&store, &rules, &opts).unwrap();
    assert_eq!(r2.inferred, 3);
    assert_eq!(r2.inferred_added, 1);
    assert_eq!(r2.inferred_removed, 1);
    assert!(r2.receipt.as_ref().unwrap().committed);
    assert_ne!(
        store.snapshot().generation.uid,
        gen_before_r2,
        "non-empty replacement above bulk_threshold must rebuild generation via replace_graph_bulk"
    );
    let t2 = inferred_triples(&store);
    assert_eq!(t2.len(), 3);
    assert!(t2.contains(&("<urn:a>".into(), "<urn:derived>".into(), "<urn:c>".into())));
    assert!(t2.contains(&("<urn:a>".into(), "<urn:derived>".into(), "<urn:b2>".into())));
    assert!(t2.contains(&(
        "<urn:a>".into(),
        "<urn:freshPred>".into(),
        "<urn:freshObj>".into()
    )));
    assert!(!t2.contains(&("<urn:a>".into(), "<urn:derived>".into(), "<urn:b>".into())));

    // 4. Emptied inferred graph (`old_count > 0 -> 0`) via bulk graph drop.
    {
        let mut txn = store.write();
        let a = txn
            .intern(&Term::NamedNode(NamedNode::new_unchecked("urn:a")))
            .unwrap();
        let p = txn
            .intern(&Term::NamedNode(NamedNode::new_unchecked("urn:p")))
            .unwrap();
        let c = txn
            .intern(&Term::NamedNode(NamedNode::new_unchecked("urn:c")))
            .unwrap();
        let b2 = txn
            .intern(&Term::NamedNode(NamedNode::new_unchecked("urn:b2")))
            .unwrap();
        txn.delete([a, p, c, Id::DEFAULT_GRAPH]).unwrap();
        txn.delete([a, p, b2, Id::DEFAULT_GRAPH]).unwrap();
        txn.commit().unwrap();
    }
    let r3 = materialize(&store, &rules, &opts).unwrap();
    assert_eq!(r3.inferred, 0);
    assert_eq!(r3.inferred_added, 0);
    assert_eq!(r3.inferred_removed, 3);
    assert_eq!(inferred_count_raw(&store), 0);
}

#[test]
fn write_full_bulk_replace_rollback_and_work_pool_credit_returns_to_zero() {
    use std::sync::atomic::{AtomicU64, Ordering};

    let live = Arc::new(AtomicU64::new(0));
    let live_res = live.clone();
    let live_rel = live.clone();
    let domain = sparkles_budget::MemoryDomain::new();
    let parent = domain.parent(
        move |bytes| {
            live_res.fetch_add(bytes, Ordering::AcqRel);
            Ok(())
        },
        move |bytes| {
            live_rel.fetch_sub(bytes, Ordering::AcqRel);
        },
    );

    let store = Store::in_memory(StoreOptions {
        bulk_threshold: 1,
        ..Default::default()
    });
    let rules = Profile::Rules(
        "[r: (?s <urn:p> ?o) -> (?s <urn:q1> ?o), (?s <urn:q2> ?o), (?s <urn:q3> ?o)]".into(),
    );
    store
        .load(&[Source::from_bytes(
            b"<urn:a> <urn:p> <urn:b> .".to_vec(),
            RdfFormat::Turtle,
            None,
        )])
        .unwrap();

    // 1. Initial materialization succeeds and returns work-pool credit to 0.
    let opts = ReasonOptions {
        threads: Some(1),
        memory_parent: Some(parent.clone()),
        ..Default::default()
    };
    let r1 = materialize(&store, &rules, &opts).unwrap();
    assert_eq!(r1.inferred, 3);
    assert_eq!(
        live.load(Ordering::Acquire),
        0,
        "work-pool credit must return to 0 after successful materialization"
    );
    let baseline = inferred_triples(&store);

    // Modify base graph so subsequent runs would replace the non-empty inferred graph.
    store
        .load(&[Source::from_bytes(
            b"<urn:x> <urn:p> <urn:y> .".to_vec(),
            RdfFormat::Turtle,
            None,
        )])
        .unwrap();

    // 2. Cancelled non-empty-old bulk replacement rolls back cleanly and returns credit to 0.
    let cancel_opts = ReasonOptions {
        threads: Some(1),
        cancel: Some(Arc::new(AtomicBool::new(true))),
        memory_parent: Some(parent.clone()),
        ..Default::default()
    };
    let err = materialize(&store, &rules, &cancel_opts).expect_err("cancelled run must fail");
    assert!(err.to_string().contains("reasoning cancelled"), "{err:#}");
    assert_eq!(
        inferred_triples(&store),
        baseline,
        "cancelled non-empty replacement must leave inferred graph intact"
    );
    assert_eq!(
        live.load(Ordering::Acquire),
        0,
        "work-pool credit must return to 0 after cancellation"
    );

    // 3. `max_inferred` limit exceeded rolls back cleanly and returns credit to 0.
    let limit_opts = ReasonOptions {
        threads: Some(1),
        max_inferred: 2,
        memory_parent: Some(parent.clone()),
        ..Default::default()
    };
    let err =
        materialize(&store, &rules, &limit_opts).expect_err("run exceeding max_inferred must fail");
    assert!(
        err.downcast_ref::<InferredLimitExceeded>().is_some(),
        "{err:#}"
    );
    assert_eq!(
        inferred_triples(&store),
        baseline,
        "max_inferred failure must leave inferred graph intact"
    );
    assert_eq!(
        live.load(Ordering::Acquire),
        0,
        "work-pool credit must return to 0 after max_inferred refusal"
    );

    // 4. Tight `max_memory` budget refusal rolls back cleanly and returns credit to 0.
    let mem_opts = ReasonOptions {
        threads: Some(1),
        max_memory: Some(1),
        memory_parent: Some(parent.clone()),
        ..Default::default()
    };
    let _err = materialize(&store, &rules, &mem_opts).expect_err("tiny memory budget must fail");
    assert_eq!(
        inferred_triples(&store),
        baseline,
        "budget refusal must leave inferred graph intact"
    );
    assert_eq!(
        live.load(Ordering::Acquire),
        0,
        "work-pool credit must return to 0 after budget refusal"
    );

    // 5. Final non-empty replacement succeeds and returns credit to 0.
    let r2 = materialize(&store, &rules, &opts).unwrap();
    assert_eq!(r2.inferred, 6);
    assert_eq!(r2.inferred_added, 3);
    assert_eq!(r2.inferred_removed, 0);
    assert_eq!(
        live.load(Ordering::Acquire),
        0,
        "work-pool credit must return to 0 after non-empty replacement"
    );
}

#[test]
fn write_full_bulk_replace_local_bnode_and_reifiers_persist() {
    let dir = tempfile::tempdir().unwrap();
    let opts_store = StoreOptions {
        bulk_threshold: 1,
        ..Default::default()
    };
    let rules = Profile::Rules(
        "[reify: (?r <urn:reifiesSrc> ?t), makeSkolem(?b, ?r) -> (?r <http://www.w3.org/1999/02/22-rdf-syntax-ns#reifies> ?t), (?b <urn:tag> <urn:v1>), (_:b0 <urn:tag> <urn:v1>)]"
            .into(),
    );
    let reason_opts = ReasonOptions {
        threads: Some(1),
        ..Default::default()
    };

    {
        let store = Store::open(dir.path(), opts_store.clone()).unwrap();
        store
            .load(&[Source::from_bytes(
                b"<urn:r1> <urn:reifiesSrc> <<( <urn:s1> <urn:p1> <urn:o1> )>> .".to_vec(),
                RdfFormat::Turtle,
                None,
            )])
            .unwrap();
        let r1 = materialize(&store, &rules, &reason_opts).unwrap();
        assert_eq!(r1.inferred, 2);
        assert_eq!(inferred_count_raw(&store), 2);
        assert!(
            store.snapshot().generation.reifiers.is_indexed(),
            "reifier index must be built for bulk-materialized rdf:reifies triples"
        );

        // Non-empty bulk replacement swapping `<urn:r1>` for `<urn:r2>`.
        {
            let mut txn = store.write();
            let r1_id = txn
                .intern(&Term::NamedNode(NamedNode::new_unchecked("urn:r1")))
                .unwrap();
            let p_id = txn
                .intern(&Term::NamedNode(NamedNode::new_unchecked("urn:reifiesSrc")))
                .unwrap();
            let old_tt = Term::Triple(Box::new(oxrdf::Triple::new(
                NamedNode::new_unchecked("urn:s1"),
                NamedNode::new_unchecked("urn:p1"),
                NamedNode::new_unchecked("urn:o1"),
            )));
            let old_tt_id = txn.intern(&old_tt).unwrap();
            let r2_id = txn
                .intern(&Term::NamedNode(NamedNode::new_unchecked("urn:r2")))
                .unwrap();
            let new_tt = Term::Triple(Box::new(oxrdf::Triple::new(
                NamedNode::new_unchecked("urn:s2"),
                NamedNode::new_unchecked("urn:p2"),
                NamedNode::new_unchecked("urn:o2"),
            )));
            let new_tt_id = txn.intern(&new_tt).unwrap();
            txn.delete([r1_id, p_id, old_tt_id, Id::DEFAULT_GRAPH])
                .unwrap();
            txn.insert([r2_id, p_id, new_tt_id, Id::DEFAULT_GRAPH])
                .unwrap();
            txn.commit().unwrap();
        }
        let r2 = materialize(&store, &rules, &reason_opts).unwrap();
        assert_eq!(r2.inferred, 3);
        assert_eq!(inferred_count_raw(&store), 3);
        let t2 = inferred_triples(&store);
        assert!(t2.iter().any(|(s, p, _)| {
            s == "<urn:r2>" && p == "<http://www.w3.org/1999/02/22-rdf-syntax-ns#reifies>"
        }));
        assert!(!t2.iter().any(|(s, _, _)| s == "<urn:r1>"));
    }

    // Reopen persistent store to verify WAL / generation durability and reifier index integrity.
    let reopened = Store::open(dir.path(), opts_store).unwrap();
    assert_eq!(inferred_count_raw(&reopened), 3);
    assert!(reopened.snapshot().generation.reifiers.is_indexed());
    let t_reopened = inferred_triples(&reopened);
    assert!(t_reopened.iter().any(|(s, p, _)| {
        s == "<urn:r2>" && p == "<http://www.w3.org/1999/02/22-rdf-syntax-ns#reifies>"
    }));
}

#[test]
fn write_full_small_delta_on_large_inferred_graph_uses_exact_wal_path() {
    let store = Store::in_memory(StoreOptions {
        bulk_threshold: 4,
        ..Default::default()
    });
    let rules = Profile::Rules("[r: (?s <urn:p> ?o) -> (?s <urn:derived> ?o)]".into());
    let opts = ReasonOptions {
        threads: Some(1),
        ..Default::default()
    };

    // Seed 6 base triples -> 6 derived triples (> bulk_threshold = 4) -> initial bulk rebuild.
    let mut ttl = String::new();
    for i in 0..6 {
        ttl.push_str(&format!("<urn:s{i}> <urn:p> <urn:o{i}> .\n"));
    }
    store
        .load(&[Source::from_bytes(
            ttl.into_bytes(),
            RdfFormat::Turtle,
            None,
        )])
        .unwrap();
    let r1 = materialize(&store, &rules, &opts).unwrap();
    assert_eq!(r1.inferred, 6);
    assert_eq!(r1.inferred_added, 6);
    assert_eq!(r1.inferred_removed, 0);
    let gen_after_initial = store.snapshot().generation.uid;

    // Add 1 base triple -> 1 derived triple added (`diff_count = 1 <= bulk_threshold = 4`).
    // Must take the exact WAL delta path (no generation rebuild!).
    store
        .load(&[Source::from_bytes(
            b"<urn:s6> <urn:p> <urn:o6> .".to_vec(),
            RdfFormat::Turtle,
            None,
        )])
        .unwrap();
    let r2 = materialize(&store, &rules, &opts).unwrap();
    assert_eq!(r2.inferred, 7);
    assert_eq!(r2.inferred_added, 1);
    assert_eq!(r2.inferred_removed, 0);
    assert!(r2.receipt.as_ref().unwrap().committed);
    assert_eq!(
        store.snapshot().generation.uid,
        gen_after_initial,
        "1-quad delta on a large inferred graph must use exact WAL path instead of bulk rebuild"
    );
    assert_eq!(inferred_count_raw(&store), 7);
}

#[test]
fn write_full_cancellation_propagates_to_commit_rebuild() {
    let store = Store::in_memory(StoreOptions {
        bulk_threshold: 1,
        ..Default::default()
    });
    let rules = Profile::Rules(
        "[r: (?s <urn:p> ?o) -> (?s <urn:q1> ?o), (?s <urn:q2> ?o), (?s <urn:q3> ?o)]".into(),
    );
    store
        .load(&[Source::from_bytes(
            b"<urn:a> <urn:p> <urn:b> .".to_vec(),
            RdfFormat::Turtle,
            None,
        )])
        .unwrap();

    // 1. Flip `cancel` inside `prepare` (right before `finish` commits the bulk rebuild).
    let cancel = Arc::new(AtomicBool::new(false));
    let cancel_in_hook = cancel.clone();
    let opts = ReasonOptions {
        threads: Some(1),
        cancel: Some(cancel.clone()),
        ..Default::default()
    };
    let err = materialize_incremental_prepared(
        &store,
        &rules,
        &Extras::default(),
        Incremental::default(),
        &opts,
        move |_, _| {
            cancel_in_hook.store(true, std::sync::atomic::Ordering::Relaxed);
            Ok(())
        },
    )
    .expect_err("cancellation before commit must abort");
    assert!(
        err.to_string().contains("cancelled"),
        "expected cancellation error, got {err:#}"
    );
    assert_eq!(
        inferred_count_raw(&store),
        0,
        "aborted commit must leave inferred graph empty"
    );

    // 2. Directly exercise `reason_write_options` propagating `cancel` into `WriteTxn`
    //    so a bulk rebuild aborts with `Error::Cancelled` before publishing.
    let cancel2 = Arc::new(AtomicBool::new(false));
    let opts2 = ReasonOptions {
        threads: Some(1),
        cancel: Some(cancel2.clone()),
        ..Default::default()
    };
    let mut txn = store.write_with(
        sparkles_core::commit::CommitKind::Reason,
        reason_write_options(&opts2),
    );
    let g = txn
        .intern(&Term::NamedNode(NamedNode::new_unchecked(INFERRED_GRAPH)))
        .unwrap();
    let s = txn
        .intern(&Term::NamedNode(NamedNode::new_unchecked("urn:a")))
        .unwrap();
    let p1 = txn
        .intern(&Term::NamedNode(NamedNode::new_unchecked("urn:q1")))
        .unwrap();
    let p2 = txn
        .intern(&Term::NamedNode(NamedNode::new_unchecked("urn:q2")))
        .unwrap();
    let o = txn
        .intern(&Term::NamedNode(NamedNode::new_unchecked("urn:b")))
        .unwrap();
    txn.replace_graph_bulk(g, vec![[s, p1, o, g], [s, p2, o, g]])
        .unwrap();
    cancel2.store(true, std::sync::atomic::Ordering::Relaxed);
    let err = txn
        .commit()
        .expect_err("cancelled bulk rebuild must abort before publish");
    assert!(
        matches!(err, sparkles_core::Error::Cancelled),
        "expected Error::Cancelled, got {err:?}"
    );
    assert_eq!(
        inferred_count_raw(&store),
        0,
        "cancelled bulk rebuild must not publish quads"
    );
}

struct SpoolOptionsGuard;

impl SpoolOptionsGuard {
    fn set(opts: QuadRunOptions) -> Self {
        let _ = test_take_write_full_spool_stats();
        test_set_write_full_run_options(Some(opts));
        Self
    }
}

impl Drop for SpoolOptionsGuard {
    fn drop(&mut self) {
        test_set_write_full_run_options(None);
        let _ = test_take_write_full_spool_stats();
    }
}

fn graph_triples(store: &Store, graph_iri: &str) -> BTreeSet<(String, String, String)> {
    let snap = store.snapshot();
    let Some(g) = snap.lookup_iri(graph_iri) else {
        return BTreeSet::new();
    };
    let mut out = BTreeSet::new();
    snap.scan(Perm::Gspo, &[g.0], |c| {
        let mut record = |s: Id, p: Id, o: Id| {
            out.insert((
                snap.term(s).unwrap().to_string(),
                snap.term(p).unwrap().to_string(),
                snap.term(o).unwrap().to_string(),
            ));
        };
        match c {
            Chunk::Block(b, s, e) => {
                for i in s..e {
                    record(Id(b.cols[1][i]), Id(b.cols[2][i]), Id(b.cols[3][i]));
                }
            }
            Chunk::Row(k) => record(Id(k[1]), Id(k[2]), Id(k[3])),
        }
        Ok(true)
    })
    .unwrap();
    out
}

fn infer_triple_strings(store: &Store, profile: &Profile) -> BTreeSet<(String, String, String)> {
    let opts = ReasonOptions {
        threads: Some(1),
        ..Default::default()
    };
    let (derived, _) = infer(store.snapshot(), profile, &opts).unwrap();
    derived
        .into_iter()
        .map(|t| {
            (
                t.subject.to_string(),
                t.predicate.to_string(),
                t.object.to_string(),
            )
        })
        .collect()
}

fn dir_entries(path: &std::path::Path) -> usize {
    std::fs::read_dir(path).unwrap().count()
}

#[test]
fn write_full_spilled_runs_parity_explicit_and_sym_trans_components_repeated_empty_and_multigraph()
{
    let spill_dir = tempfile::tempdir().unwrap();
    let _guard = SpoolOptionsGuard::set(QuadRunOptions {
        max_run_quads: 8,
        max_merge_fan_in: 2,
        merge_io_buf_bytes: 4096,
        max_disk_bytes: None,
        temp_dir: Some(spill_dir.path().to_path_buf()),
        ..Default::default()
    });

    let store = Store::in_memory(StoreOptions {
        bulk_threshold: 4,
        ..Default::default()
    });
    let keep_graph = "urn:keep-graph";
    let mut ttl = String::from(
        "@prefix ex: <http://ex.org/> .\n\
         @prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .\n\
         @prefix owl: <http://www.w3.org/2002/07/owl#> .\n\
         ex:connected a owl:SymmetricProperty, owl:TransitiveProperty ;\n\
             rdfs:domain ex:Node ;\n\
             rdfs:range ex:Node .\n\
         ex:Node rdfs:subClassOf ex:Entity .\n\
         ex:Sub rdfs:subClassOf ex:Sup .\n\
         ex:solo a ex:Sub .\n\
         ex:sa1 owl:sameAs ex:sa2 .\n\
         ex:sa1 ex:label ex:val .\n",
    );
    for i in 0..7 {
        ttl.push_str(&format!("ex:n{i} ex:connected ex:n{} .\n", i + 1));
    }
    for i in 10..13 {
        ttl.push_str(&format!("ex:n{i} ex:connected ex:n{} .\n", i + 1));
    }
    store
        .load(&[Source::from_bytes(
            ttl.into_bytes(),
            RdfFormat::Turtle,
            None,
        )])
        .unwrap();
    store
        .load(&[Source::from_bytes(
            b"<http://ex.org/otherS> <http://ex.org/otherP> <http://ex.org/otherO> .\n\
              <http://ex.org/otherS2> <http://ex.org/otherP2> \"isolated\" ."
                .to_vec(),
            RdfFormat::Turtle,
            Some(NamedNode::new_unchecked(keep_graph)),
        )])
        .unwrap();
    let keep_baseline = graph_triples(&store, keep_graph);
    assert_eq!(keep_baseline.len(), 2);

    let opts = ReasonOptions {
        threads: Some(1),
        ..Default::default()
    };

    // Confirm compact symmetric+transitive components are active on this input.
    let closed = infer_compressed(store.snapshot(), &Profile::OwlRl, &opts).unwrap();
    assert!(
        closed
            .compact_component_predicates()
            .contains(&Term::NamedNode(NamedNode::new_unchecked(
                "http://ex.org/connected"
            ))),
        "expected ex:connected to run in compact symmetric+transitive mode"
    );

    // 1. Initial spilled materialization (`BulkRebuild`) matches in-memory `infer` exactly.
    let expected1 = infer_triple_strings(&store, &Profile::OwlRl);
    let r1 = materialize(&store, &Profile::OwlRl, &opts).unwrap();
    let stats1 = test_take_write_full_spool_stats().expect("spool stats recorded");
    assert!(
        stats1.spilled,
        "expected spilled runs under max_run_quads=8"
    );
    assert!(stats1.run_count >= 1);
    assert!(stats1.disk_bytes > 0);
    assert!(stats1.peak_disk_bytes >= stats1.disk_bytes);
    let temp_dir1 = stats1
        .temp_dir_path
        .as_ref()
        .expect("spilled runs must record their private temp dir");
    assert!(
        !temp_dir1.exists(),
        "spilled temporary run directory {temp_dir1:?} must be deleted after commit"
    );
    assert_eq!(stats1.replace_path, Some(GraphReplacePath::BulkRebuild));
    assert_eq!(
        dir_entries(spill_dir.path()),
        0,
        "spilled temporary run directory must be cleaned up after commit"
    );
    assert_eq!(r1.inferred as usize, expected1.len());
    assert_eq!(r1.inferred_added as usize, expected1.len());
    assert_eq!(r1.inferred_removed, 0);
    assert_eq!(inferred_triples(&store), expected1);
    assert_eq!(
        graph_triples(&store, keep_graph),
        keep_baseline,
        "unrelated named graph must remain untouched"
    );

    // 2. Unchanged re-materialization takes `NoOp` with zero commit and cleans up temp dir.
    let gen_before_noop = store.snapshot().generation.uid;
    let r_noop = materialize(&store, &Profile::OwlRl, &opts).unwrap();
    let stats_noop = test_take_write_full_spool_stats().expect("spool stats recorded");
    assert!(stats_noop.spilled);
    assert_eq!(stats_noop.replace_path, Some(GraphReplacePath::NoOp));
    assert_eq!(r_noop.inferred as usize, expected1.len());
    assert_eq!(r_noop.inferred_added, 0);
    assert_eq!(r_noop.inferred_removed, 0);
    assert!(!r_noop.receipt.as_ref().unwrap().committed);
    assert_eq!(store.snapshot().generation.uid, gen_before_noop);
    assert_eq!(dir_entries(spill_dir.path()), 0);

    // 3. Repeated replacement bridging the two symmetric+transitive components.
    store
        .load(&[Source::from_bytes(
            b"@prefix ex: <http://ex.org/> .\nex:n7 ex:connected ex:n10 .".to_vec(),
            RdfFormat::Turtle,
            None,
        )])
        .unwrap();
    let expected2 = infer_triple_strings(&store, &Profile::OwlRl);
    assert!(expected2.len() > expected1.len());
    let r2 = materialize(&store, &Profile::OwlRl, &opts).unwrap();
    let stats2 = test_take_write_full_spool_stats().expect("spool stats recorded");
    assert!(stats2.spilled);
    assert_eq!(stats2.replace_path, Some(GraphReplacePath::BulkRebuild));
    assert_eq!(r2.inferred as usize, expected2.len());
    assert!(r2.inferred_added > 0);
    assert_eq!(inferred_triples(&store), expected2);
    assert_eq!(graph_triples(&store, keep_graph), keep_baseline);
    assert_eq!(dir_entries(spill_dir.path()), 0);

    // 4. Small-delta replacement (`WalDelta`) while runs are spilled on disk.
    //    Add one explicit `ex:solo2 a ex:Sub` (derives 1 new triple `ex:solo2 a ex:Sup`,
    //    plus `owl:Thing`/`rdfs:Resource` if any — keep below `bulk_threshold = 4`).
    {
        let wal_store = Store::in_memory(StoreOptions {
            bulk_threshold: 500,
            ..Default::default()
        });
        wal_store
            .load(&[Source::from_bytes(
                b"@prefix ex: <http://ex.org/> .\n\
                  @prefix owl: <http://www.w3.org/2002/07/owl#> .\n\
                  ex:p a owl:SymmetricProperty, owl:TransitiveProperty .\n\
                  ex:a ex:p ex:b . ex:b ex:p ex:c . ex:c ex:p ex:d . ex:d ex:p ex:e ."
                    .to_vec(),
                RdfFormat::Turtle,
                None,
            )])
            .unwrap();
        let exp_w1 = infer_triple_strings(&wal_store, &Profile::OwlRl);
        let rw1 = materialize(&wal_store, &Profile::OwlRl, &opts).unwrap();
        let sw1 = test_take_write_full_spool_stats().expect("spool stats recorded");
        assert!(sw1.spilled);
        assert_eq!(sw1.replace_path, Some(GraphReplacePath::WalDelta));
        assert_eq!(rw1.inferred as usize, exp_w1.len());
        assert_eq!(inferred_triples(&wal_store), exp_w1);

        wal_store
            .load(&[Source::from_bytes(
                b"@prefix ex: <http://ex.org/> .\nex:e ex:p ex:f .".to_vec(),
                RdfFormat::Turtle,
                None,
            )])
            .unwrap();
        let exp_w2 = infer_triple_strings(&wal_store, &Profile::OwlRl);
        let rw2 = materialize(&wal_store, &Profile::OwlRl, &opts).unwrap();
        let sw2 = test_take_write_full_spool_stats().expect("spool stats recorded");
        assert!(sw2.spilled);
        assert_eq!(sw2.replace_path, Some(GraphReplacePath::WalDelta));
        assert_eq!(rw2.inferred as usize, exp_w2.len());
        assert_eq!(inferred_triples(&wal_store), exp_w2);
        assert_eq!(dir_entries(spill_dir.path()), 0);
    }

    // 5. Empty default graph: OwlRl shrinks to axiomatic triples (matching `infer`), and
    //    RdfsSimple (no axiomatic triples) performs a true 0-triple empty replacement while
    //    preserving `keep_graph`.
    {
        let snap = store.snapshot();
        let keys = snap.scan_keys(Perm::Gspo, &[Id::DEFAULT_GRAPH.0]).unwrap();
        let mut txn = store.write();
        for k in keys {
            txn.delete(Perm::Gspo.to_quad(&k)).unwrap();
        }
        txn.commit().unwrap();
    }
    let expected_axioms = infer_triple_strings(&store, &Profile::OwlRl);
    let r_axioms = materialize(&store, &Profile::OwlRl, &opts).unwrap();
    let _stats_axioms = test_take_write_full_spool_stats().expect("spool stats recorded");
    assert_eq!(r_axioms.inferred as usize, expected_axioms.len());
    assert!(r_axioms.inferred_removed > 0);
    assert_eq!(inferred_triples(&store), expected_axioms);
    assert_eq!(dir_entries(spill_dir.path()), 0);

    let r_empty = materialize(&store, &Profile::RdfsSimple, &opts).unwrap();
    let stats_empty = test_take_write_full_spool_stats().expect("spool stats recorded");
    assert!(!stats_empty.spilled);
    assert_eq!(r_empty.inferred, 0);
    assert_eq!(r_empty.inferred_added, 0);
    assert_eq!(r_empty.inferred_removed as usize, expected_axioms.len());
    assert_eq!(inferred_count_raw(&store), 0);
    assert_eq!(
        graph_triples(&store, keep_graph),
        keep_baseline,
        "empty replacement of inferred graph must not affect other named graphs"
    );
    assert_eq!(dir_entries(spill_dir.path()), 0);

    // 6. Repopulate after empty replacement and verify exact parity again.
    store
        .load(&[Source::from_bytes(
            b"@prefix ex: <http://ex.org/> .\n\
              @prefix owl: <http://www.w3.org/2002/07/owl#> .\n\
              ex:connected a owl:SymmetricProperty, owl:TransitiveProperty .\n\
              ex:x0 ex:connected ex:x1 . ex:x1 ex:connected ex:x2 . ex:x2 ex:connected ex:x3 . ex:x3 ex:connected ex:x4 ."
                .to_vec(),
            RdfFormat::Turtle,
            None,
        )])
        .unwrap();
    let expected3 = infer_triple_strings(&store, &Profile::OwlRl);
    let r3 = materialize(&store, &Profile::OwlRl, &opts).unwrap();
    let stats3 = test_take_write_full_spool_stats().expect("spool stats recorded");
    assert!(stats3.spilled);
    assert_eq!(r3.inferred as usize, expected3.len());
    assert_eq!(r3.inferred_added as usize, expected3.len());
    assert_eq!(r3.inferred_removed, 0);
    assert_eq!(inferred_triples(&store), expected3);
    assert_eq!(graph_triples(&store, keep_graph), keep_baseline);
    assert_eq!(dir_entries(spill_dir.path()), 0);
}

#[test]
fn write_full_spilled_local_bnode_collision_deduplicates_across_runs() {
    let spill_dir = tempfile::tempdir().unwrap();
    let _guard = SpoolOptionsGuard::set(QuadRunOptions {
        max_run_quads: 2,
        max_merge_fan_in: 2,
        merge_io_buf_bytes: 4096,
        max_disk_bytes: None,
        temp_dir: Some(spill_dir.path().to_path_buf()),
        ..Default::default()
    });

    let store = Store::in_memory(StoreOptions {
        bulk_threshold: 1,
        ..Default::default()
    });
    store
        .load(&[Source::from_bytes(
            b"<urn:a> <urn:p> <urn:o1> .\n<urn:a> <urn:p> <urn:o2> .\n<urn:a> <urn:p> <urn:o3> ."
                .to_vec(),
            RdfFormat::Turtle,
            None,
        )])
        .unwrap();
    // `_:b0` parses to store bnode 0 while `makeSkolem` for `<urn:a>` also translates to
    // store bnode 0; with `max_run_quads = 2`, duplicates land in separate spilled runs
    // and must be deduplicated cleanly by `SortedQuadRuns`.
    let rules = Profile::Rules(
        "[collide: (?s <urn:p> ?o), makeSkolem(?b, ?s) -> (_:b0 <urn:q> ?o), (?b <urn:q> ?o)]"
            .into(),
    );
    let opts = ReasonOptions {
        threads: Some(1),
        ..Default::default()
    };
    let report = materialize(&store, &rules, &opts).unwrap();
    let stats = test_take_write_full_spool_stats().expect("spool stats recorded");
    assert!(stats.spilled);
    assert_eq!(report.inferred, 3);
    assert_eq!(report.inferred_added, 3);
    assert_eq!(report.inferred_removed, 0);
    assert_eq!(inferred_count_raw(&store), 3);
    assert_eq!(inferred_triples(&store).len(), 3);
    assert_eq!(dir_entries(spill_dir.path()), 0);
}

#[test]
fn write_full_spilled_cancellation_disk_budget_and_memory_budget_rollback() {
    use std::sync::atomic::{AtomicU64, Ordering};

    let spill_dir = tempfile::tempdir().unwrap();
    let live = Arc::new(AtomicU64::new(0));
    let live_res = live.clone();
    let live_rel = live.clone();
    let domain = sparkles_budget::MemoryDomain::new();
    let parent = domain.parent(
        move |bytes| {
            live_res.fetch_add(bytes, Ordering::AcqRel);
            Ok(())
        },
        move |bytes| {
            live_rel.fetch_sub(bytes, Ordering::AcqRel);
        },
    );

    let sym_ttl = b"@prefix ex: <http://ex.org/> .\n\
        @prefix owl: <http://www.w3.org/2002/07/owl#> .\n\
        ex:p a owl:SymmetricProperty, owl:TransitiveProperty .\n\
        ex:n0 ex:p ex:n1 . ex:n1 ex:p ex:n2 . ex:n2 ex:p ex:n3 . ex:n3 ex:p ex:n4 . ex:n4 ex:p ex:n5 .";

    // 1. Mid-pipeline cancellation fired right as `write_full` begins leaves an empty
    //    store completely untouched (no orphan `INFERRED_GRAPH` IRI, zero leaked credit).
    {
        let _guard = SpoolOptionsGuard::set(QuadRunOptions {
            max_run_quads: 4,
            max_merge_fan_in: 2,
            merge_io_buf_bytes: 4096,
            max_disk_bytes: None,
            temp_dir: Some(spill_dir.path().to_path_buf()),
            ..Default::default()
        });
        let store = Store::in_memory(StoreOptions {
            bulk_threshold: 1,
            ..Default::default()
        });
        store
            .load(&[Source::from_bytes(
                sym_ttl.to_vec(),
                RdfFormat::Turtle,
                None,
            )])
            .unwrap();
        let cancel = Arc::new(AtomicBool::new(false));
        let cancel_on_write = cancel.clone();
        let opts = ReasonOptions {
            threads: Some(1),
            cancel: Some(cancel),
            memory_parent: Some(parent.clone()),
            progress: Some(Arc::new(move |_f, msg| {
                if msg == "writing inferred graph" {
                    cancel_on_write.store(true, Ordering::Relaxed);
                }
            })),
            ..Default::default()
        };
        let err = materialize(&store, &Profile::OwlRl, &opts)
            .expect_err("cancellation at write_full entry must fail");
        assert!(err.to_string().contains("reasoning cancelled"), "{err:#}");
        assert_eq!(inferred_count_raw(&store), 0);
        assert!(
            store.snapshot().lookup_iri(INFERRED_GRAPH).is_none(),
            "cancelled empty-store write_full must not leak INFERRED_GRAPH into dvocab"
        );
        assert_eq!(live.load(Ordering::Acquire), 0);
        assert_eq!(dir_entries(spill_dir.path()), 0);
    }

    // 2. Disk spill budget refusal (`max_disk_bytes = Some(1)`) on empty store rolls back
    //    `INFERRED_GRAPH`, temp files, and work-pool credit cleanly.
    {
        let _guard = SpoolOptionsGuard::set(QuadRunOptions {
            max_run_quads: 4,
            max_merge_fan_in: 2,
            merge_io_buf_bytes: 4096,
            max_disk_bytes: Some(1),
            temp_dir: Some(spill_dir.path().to_path_buf()),
            ..Default::default()
        });
        let store = Store::in_memory(StoreOptions {
            bulk_threshold: 1,
            ..Default::default()
        });
        store
            .load(&[Source::from_bytes(
                sym_ttl.to_vec(),
                RdfFormat::Turtle,
                None,
            )])
            .unwrap();
        let opts = ReasonOptions {
            threads: Some(1),
            memory_parent: Some(parent.clone()),
            ..Default::default()
        };
        let err = materialize(&store, &Profile::OwlRl, &opts)
            .expect_err("max_disk_bytes=1 spill must fail");
        assert!(
            matches!(
                err.downcast_ref::<sparkles_core::Error>(),
                Some(sparkles_core::Error::BudgetExceeded(b))
                    if b.kind == sparkles_core::BudgetKind::Spill
            ),
            "expected Spill BudgetExceeded, got {err:#}"
        );
        assert_eq!(inferred_count_raw(&store), 0);
        assert!(
            store.snapshot().lookup_iri(INFERRED_GRAPH).is_none(),
            "failed spill must discard newly interned INFERRED_GRAPH IRI"
        );
        assert_eq!(live.load(Ordering::Acquire), 0);
        assert_eq!(dir_entries(spill_dir.path()), 0);
    }

    // 3. Pre-existing non-empty inferred graph: disk spill refusal, parent memory refusal,
    //    and `clear()` via bounded `replace_graph_runs(Empty)`.
    {
        let store = Store::in_memory(StoreOptions {
            bulk_threshold: 1,
            ..Default::default()
        });
        store
            .load(&[Source::from_bytes(
                sym_ttl.to_vec(),
                RdfFormat::Turtle,
                None,
            )])
            .unwrap();
        let opts = ReasonOptions {
            threads: Some(1),
            memory_parent: Some(parent.clone()),
            ..Default::default()
        };
        let r1 = materialize(&store, &Profile::OwlRl, &opts).unwrap();
        assert!(r1.inferred > 20);
        assert_eq!(live.load(Ordering::Acquire), 0);
        let baseline = inferred_triples(&store);
        let baseline_commit = store.snapshot().commit;

        // Add another edge so re-materialization would expand the component.
        store
            .load(&[Source::from_bytes(
                b"@prefix ex: <http://ex.org/> .\nex:n5 ex:p ex:n6 .".to_vec(),
                RdfFormat::Turtle,
                None,
            )])
            .unwrap();
        let commit_after_load = store.snapshot().commit;
        assert!(commit_after_load > baseline_commit);

        // 3a. Disk spill refusal leaves pre-existing inferred graph intact.
        {
            let _guard = SpoolOptionsGuard::set(QuadRunOptions {
                max_run_quads: 4,
                max_merge_fan_in: 2,
                merge_io_buf_bytes: 4096,
                max_disk_bytes: Some(1),
                temp_dir: Some(spill_dir.path().to_path_buf()),
                ..Default::default()
            });
            let _err = materialize(&store, &Profile::OwlRl, &opts)
                .expect_err("disk spill refusal on non-empty replacement must fail");
            assert_eq!(inferred_triples(&store), baseline);
            assert_eq!(store.snapshot().commit, commit_after_load);
            assert_eq!(live.load(Ordering::Acquire), 0);
            assert_eq!(dir_entries(spill_dir.path()), 0);
        }

        // 3b. Parent work-pool refusal during `write_full` spill admission leaves store intact.
        {
            let cap_live = Arc::new(AtomicU64::new(0));
            let cap_res = cap_live.clone();
            let cap_rel = cap_live.clone();
            // Cap the parent pool tightly enough that forcing a large `merge_io_buf_bytes`
            // spill charge fails inside `write_full` while `derive` succeeds.
            let cap_bytes = 2 * 1024 * 1024;
            let cap_domain = sparkles_budget::MemoryDomain::new();
            let cap_parent = cap_domain.parent(
                move |bytes| {
                    let prev = cap_res.fetch_add(bytes, Ordering::AcqRel);
                    if prev.saturating_add(bytes) > cap_bytes {
                        cap_res.fetch_sub(bytes, Ordering::AcqRel);
                        return Err(sparkles_budget::ParentRefused::Limit {
                            limit: cap_bytes,
                            requested: prev.saturating_add(bytes),
                            scope: sparkles_budget::Scope::Work,
                        });
                    }
                    Ok(())
                },
                move |bytes| {
                    cap_rel.fetch_sub(bytes, Ordering::AcqRel);
                },
            );
            let _guard = SpoolOptionsGuard::set(QuadRunOptions {
                max_run_quads: 4,
                max_merge_fan_in: 2,
                merge_io_buf_bytes: 1024 * 1024, // 3 MiB spill charge > 2 MiB parent cap
                max_disk_bytes: None,
                temp_dir: Some(spill_dir.path().to_path_buf()),
                ..Default::default()
            });
            let cap_opts = ReasonOptions {
                threads: Some(1),
                memory_parent: Some(cap_parent),
                ..Default::default()
            };
            let err = materialize(&store, &Profile::OwlRl, &cap_opts)
                .expect_err("parent work-pool refusal during write_full spill must fail");
            assert!(
                err.downcast_ref::<sparkles_budget::ParentRefused>()
                    .is_some(),
                "expected ParentRefused, got {err:#}"
            );
            assert_eq!(inferred_triples(&store), baseline);
            assert_eq!(store.snapshot().commit, commit_after_load);
            assert_eq!(cap_live.load(Ordering::Acquire), 0);
            assert_eq!(dir_entries(spill_dir.path()), 0);
        }

        // 3c. `clear(&store)` removes all inferred triples via bounded `replace_graph_runs(Empty)`.
        let removed = clear(&store).unwrap();
        assert_eq!(removed as usize, baseline.len());
        assert_eq!(inferred_count_raw(&store), 0);
    }
}

#[test]
fn write_full_full_codec_working_set_admitted_and_refused_when_unfit() {
    let spill_dir = tempfile::tempdir().unwrap();
    let mut ttl = String::from(
        "@prefix ex: <http://ex.org/> .\n\
         @prefix owl: <http://www.w3.org/2002/07/owl#> .\n\
         ex:p a owl:SymmetricProperty, owl:TransitiveProperty .\n",
    );
    for i in 0..19 {
        ttl.push_str(&format!("ex:n{i} ex:p ex:n{} .\n", i + 1));
    }

    // 1. Pinned 32k-row block codec working set (~6.5 MiB) is refused cleanly under a
    //    2 MiB `max_memory` cap even though `(fan_in + 1) * merge_io_buf_bytes` is only
    //    12 KiB.
    {
        let store = Store::in_memory(StoreOptions {
            bulk_threshold: 4,
            ..Default::default()
        });
        store
            .load(&[Source::from_bytes(
                ttl.as_bytes().to_vec(),
                RdfFormat::Turtle,
                None,
            )])
            .unwrap();
        let run_opts = QuadRunOptions {
            max_run_quads: 4,
            max_block_rows: DEFAULT_MAX_BLOCK_ROWS,
            max_merge_fan_in: 2,
            merge_io_buf_bytes: 4096,
            max_disk_bytes: None,
            temp_dir: Some(spill_dir.path().to_path_buf()),
        };
        let full_ws = run_opts.codec_working_set_bytes();
        assert!(
            full_ws > 4 * 1024 * 1024,
            "full 32k-row codec working set ({full_ws}) must exceed 4 MiB"
        );
        let _guard = SpoolOptionsGuard::set(run_opts);
        let opts = ReasonOptions {
            max_memory: Some(2 * 1024 * 1024),
            threads: Some(1),
            ..Default::default()
        };
        let err = materialize(&store, &Profile::OwlRl, &opts)
            .expect_err("2 MiB cap cannot cover 32k-row codec working set");
        assert!(
            err.downcast_ref::<budget::MemoryExceeded>().is_some(),
            "expected MemoryExceeded, got {err:#}"
        );
        assert_eq!(inferred_count_raw(&store), 0);
        assert!(
            store.snapshot().lookup_iri(INFERRED_GRAPH).is_none(),
            "refused codec admission must not leak INFERRED_GRAPH"
        );
        assert_eq!(dir_entries(spill_dir.path()), 0);
    }

    // 2. When `max_memory` covers the full codec working set, `write_full` admits both
    //    the compaction working set and the exact full replay working set in
    //    `staging_held` (well above the I/O-only `(run_count + 1) * merge_io_buf_bytes`).
    {
        let store = Store::in_memory(StoreOptions {
            bulk_threshold: 4,
            ..Default::default()
        });
        store
            .load(&[Source::from_bytes(
                ttl.as_bytes().to_vec(),
                RdfFormat::Turtle,
                None,
            )])
            .unwrap();
        let run_opts = QuadRunOptions {
            max_run_quads: 8,
            max_block_rows: 1024,
            max_merge_fan_in: 2,
            merge_io_buf_bytes: 4096,
            max_disk_bytes: None,
            temp_dir: Some(spill_dir.path().to_path_buf()),
        };
        let expected_codec_ws = run_opts.codec_working_set_bytes();
        assert!(expected_codec_ws > 3 * 4096 * 10);
        let _guard = SpoolOptionsGuard::set(run_opts.clone());
        let cap = 4 * 1024 * 1024;
        let opts = ReasonOptions {
            max_memory: Some(cap),
            threads: Some(1),
            ..Default::default()
        };
        let report = materialize(&store, &Profile::OwlRl, &opts).unwrap();
        let stats = test_take_write_full_spool_stats().expect("spool stats recorded");
        assert!(stats.spilled);
        assert_eq!(stats.replace_path, Some(GraphReplacePath::BulkRebuild));
        assert!(stats.staged_bulk_runs);
        assert_eq!(stats.max_block_rows, 1024);
        assert_eq!(stats.codec_working_set_bytes, expected_codec_ws);
        let expected_replay_ws = run_opts.replay_working_set_bytes_for(stats.run_count);
        assert_eq!(stats.replay_working_set_bytes, expected_replay_ws);
        assert_eq!(stats.staging_held_bytes, expected_replay_ws);
        assert!(
            stats.staging_held_bytes > (stats.run_count + 1) * 4096,
            "staging_held ({}) must include decoded-key buffers and codec scratch, not only I/O buffers",
            stats.staging_held_bytes
        );
        assert!(
            report.peak_bytes as usize >= expected_codec_ws,
            "peak_bytes ({}) must account for full codec working set ({expected_codec_ws})",
            report.peak_bytes
        );
        assert!(report.peak_bytes as usize <= cap);
        assert_eq!(dir_entries(spill_dir.path()), 0);
    }

    // 3. Without a test override, when remaining `max_memory` headroom at `write_full`
    //    entry cannot cover either an in-memory buffer or the minimum spill codec
    //    working set (including the active codec's internal working set), `write_full`
    //    refuses cleanly before spilling.
    {
        let store = Store::in_memory(StoreOptions {
            bulk_threshold: 4,
            ..Default::default()
        });
        store
            .load(&[Source::from_bytes(
                ttl.as_bytes().to_vec(),
                RdfFormat::Turtle,
                None,
            )])
            .unwrap();
        let exec = pool::Exec::admit(Some(1), None, None).unwrap();
        let opts = ReasonOptions {
            max_memory: Some(4 * 1024 * 1024),
            threads: Some(1),
            ..Default::default()
        };
        let mut txn = store.write();
        let snap = txn.base().clone();
        let d = derive(
            &exec,
            snap.clone(),
            &Profile::OwlRl,
            &Extras::default(),
            &[Id::DEFAULT_GRAPH],
            &opts,
        )
        .unwrap();
        let min_codec_ws = sparkles_core::builder::compaction_working_set_bytes(1, 2, 4096);
        // Pin all remaining budget except 8 KiB (< min_codec_ws and < 785 * 32 bytes).
        let leave = 8 * 1024;
        assert!(leave < min_codec_ws);
        let _pin = Held::try_new(&d.budget, d.budget.available().saturating_sub(leave)).unwrap();
        let err = write_full(&mut txn, &snap, &d, &opts, None)
            .err()
            .expect("remaining max_memory below minimum codec working set must refuse");
        assert!(
            err.downcast_ref::<budget::MemoryExceeded>().is_some(),
            "expected MemoryExceeded, got {err:#}"
        );
        drop(_pin);
        drop(txn);
        assert_eq!(inferred_count_raw(&store), 0);
        assert!(store.snapshot().lookup_iri(INFERRED_GRAPH).is_none());
    }
}

#[test]
fn write_full_parent_only_budget_spills_and_succeeds() {
    use std::sync::atomic::{AtomicU64, Ordering};

    let store = Store::in_memory(StoreOptions {
        bulk_threshold: 256,
        ..Default::default()
    });
    // 400-node symmetric+transitive clique: >= 159,601 derived triples (> 5.12 MiB raw
    // `[Id; 4]` quads). Under a 4 MiB parent-only grant (`max_memory: None`), an
    // unspilled buffer would exceed the parent cap; `write_full` must flush to disk,
    // cap `max_run_quads` and codec parameters to fit the parent allowance, and commit.
    let mut ttl = String::from(
        "@prefix ex: <http://ex.org/> .\n\
         @prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .\n\
         @prefix owl: <http://www.w3.org/2002/07/owl#> .\n\
         ex:connected a owl:SymmetricProperty, owl:TransitiveProperty ;\n\
             rdfs:domain ex:Node ;\n\
             rdfs:range ex:Node .\n\
         ex:Node rdfs:subClassOf ex:Entity .\n",
    );
    for i in 0..399 {
        ttl.push_str(&format!("ex:n{i} ex:connected ex:n{} .\n", i + 1));
    }
    store
        .load(&[Source::from_bytes(
            ttl.into_bytes(),
            RdfFormat::Turtle,
            None,
        )])
        .unwrap();

    let cap_bytes: u64 = 4 * 1024 * 1024;
    let live = Arc::new(AtomicU64::new(0));
    let peak = Arc::new(AtomicU64::new(0));
    let live_res = live.clone();
    let peak_res = peak.clone();
    let live_rel = live.clone();
    let domain = sparkles_budget::MemoryDomain::new();
    let parent = domain.parent(
        move |bytes| {
            let mut cur = live_res.load(Ordering::Acquire);
            loop {
                let next = cur.saturating_add(bytes);
                if next > cap_bytes {
                    return Err(sparkles_budget::ParentRefused::Limit {
                        limit: cap_bytes,
                        requested: next,
                        scope: sparkles_budget::Scope::Work,
                    });
                }
                match live_res.compare_exchange_weak(cur, next, Ordering::AcqRel, Ordering::Acquire)
                {
                    Ok(_) => {
                        peak_res.fetch_max(next, Ordering::Relaxed);
                        return Ok(());
                    }
                    Err(now) => cur = now,
                }
            }
        },
        move |bytes| {
            live_rel.fetch_sub(bytes, Ordering::AcqRel);
        },
    );

    let closed = infer_compressed(
        store.snapshot(),
        &Profile::OwlRl,
        &ReasonOptions {
            threads: Some(1),
            max_inferred: usize::MAX,
            ..Default::default()
        },
    )
    .unwrap();
    let expected_count = closed.exact_derived_count().unwrap();
    assert!(expected_count >= 159_601);

    // Clear any stale test stats and run with `max_memory: None` and bounded `memory_parent`.
    let _ = test_take_write_full_spool_stats();
    let opts = ReasonOptions {
        max_memory: None,
        memory_parent: Some(parent),
        max_inferred: usize::MAX,
        threads: Some(1),
        ..Default::default()
    };
    let report = materialize(&store, &Profile::OwlRl, &opts)
        .expect("parent-only 4 MiB grant must spill and succeed");
    let stats = test_take_write_full_spool_stats().expect("spool stats recorded");
    assert!(stats.spilled, "parent-only 4 MiB grant must spill runs");
    assert_eq!(stats.replace_path, Some(GraphReplacePath::BulkRebuild));
    assert!(stats.staged_bulk_runs);
    assert_eq!(report.inferred as u128, expected_count);
    assert_eq!(report.inferred_added as u128, expected_count);
    assert_eq!(report.inferred_removed, 0);
    assert_eq!(inferred_count_raw(&store) as u128, expected_count);
    assert!(
        peak.load(Ordering::Acquire) <= cap_bytes,
        "parent peak {} exceeded cap {cap_bytes}",
        peak.load(Ordering::Acquire)
    );
    assert_eq!(
        live.load(Ordering::Acquire),
        0,
        "parent credit must be fully released"
    );
    if let Some(temp_dir) = stats.temp_dir_path {
        assert!(!temp_dir.exists(), "temp run dir must be removed on commit");
    }
}

#[test]
fn write_full_precommit_parity_reads_staged_runs_directly_under_tight_budget() {
    let store = Store::in_memory(StoreOptions {
        bulk_threshold: 4,
        ..Default::default()
    });
    // Size the symmetric+transitive clique dynamically from the active codec's minimum
    // compaction working set (LZ4 vs zstd) so `tight_limit` covers `derive_peak` plus
    // spill/compaction headroom while staying strictly smaller than the raw `Vec<[Id; 4]>`
    // size.
    let min_codec_ws = sparkles_core::builder::compaction_working_set_bytes(1, 2, 4096);
    let target_raw_bytes = (min_codec_ws + 1280 * 1024).max(1280 * 1024);
    let min_quads = target_raw_bytes.div_ceil(size_of::<[Id; 4]>());
    let nodes = ((min_quads as f64).sqrt().ceil() as usize + 2).max(200);
    let mut ttl = String::from(
        "@prefix ex: <http://ex.org/> .\n\
         @prefix owl: <http://www.w3.org/2002/07/owl#> .\n\
         ex:connected a owl:SymmetricProperty, owl:TransitiveProperty .\n",
    );
    for i in 0..(nodes - 1) {
        ttl.push_str(&format!("ex:n{i} ex:connected ex:n{} .\n", i + 1));
    }
    store
        .load(&[Source::from_bytes(
            ttl.into_bytes(),
            RdfFormat::Turtle,
            None,
        )])
        .unwrap();

    let probe = infer_compressed(
        store.snapshot(),
        &Profile::OwlRl,
        &ReasonOptions {
            threads: Some(1),
            ..Default::default()
        },
    )
    .unwrap();
    let expected_count = probe.exact_derived_count().unwrap();
    let raw_vec_bytes = (expected_count as usize) * size_of::<[Id; 4]>();
    let derive_peak = probe.report.peak_bytes as usize;
    assert!(raw_vec_bytes > 1024 * 1024);

    // Cap the entire run at `max(derive_peak + min_codec_ws + 192 KiB, 1 MiB)`, which is
    // strictly smaller than `raw_vec_bytes`. Re-materializing `Vec<[Id; 4]>` during
    // `CompareAgainstBoundedFull` cannot possibly fit; `write_full` must stage
    // `SortedQuadRuns` directly and pre-commit parity must traverse `staged_bulk_runs()`.
    let tight_limit = (derive_peak + min_codec_ws + 192 * 1024).max(1024 * 1024);
    assert!(
        tight_limit < raw_vec_bytes,
        "tight_limit ({tight_limit}) must be strictly smaller than full raw Vec ({raw_vec_bytes})"
    );

    let opts = ReasonOptions {
        max_memory: Some(tight_limit),
        max_inferred: usize::MAX,
        threads: Some(1),
        ..Default::default()
    };
    let controls = contract::ContractControls {
        mode: contract::MaintenanceMode::PinnedFullRecompute,
        parity: Some(contract::ParityConfig {
            mode: contract::ParityMode::CompareAgainstBoundedFull,
            fail_on_mismatch: true,
            verify_zset: false,
            limits: contract::ParityLimits {
                max_memory_bytes: Some(128 * 1024 * 1024),
                ..Default::default()
            },
            hook: None,
        }),
        ..Default::default()
    };
    let _ = test_take_write_full_spool_stats();
    let outcome = materialize_contract(
        &store,
        &Profile::OwlRl,
        &Extras::default(),
        Incremental::default(),
        &opts,
        &controls,
    )
    .expect("CompareAgainstBoundedFull must succeed via staged runs under tight budget");
    let stats = test_take_write_full_spool_stats().expect("spool stats recorded");
    assert!(stats.spilled, "tight budget must spill runs to disk");
    assert_eq!(stats.replace_path, Some(GraphReplacePath::BulkRebuild));
    assert!(
        stats.staged_bulk_runs,
        "CompareAgainstBoundedFull must stage SortedQuadRuns directly without bulk Vec re-materialization"
    );
    assert!(
        outcome.report.peak_bytes as usize <= tight_limit,
        "peak_bytes {} exceeded tight limit {tight_limit}",
        outcome.report.peak_bytes
    );
    let parity = outcome.parity.expect("pre-commit parity report expected");
    assert!(parity.passed, "pre-commit parity failed: {parity:?}");
    assert_eq!(outcome.report.inferred as u128, expected_count);
    assert_eq!(inferred_count_raw(&store) as u128, expected_count);

    // Also verify `contract::verify_staged_txn_parity` directly on an uncommitted txn
    // whose only staged bulk state is `staged_bulk_runs()`.
    let store2 = Store::in_memory(StoreOptions {
        bulk_threshold: 4,
        ..Default::default()
    });
    store2
        .load(&[Source::from_bytes(
            b"@prefix ex: <http://ex.org/> .\n\
              @prefix owl: <http://www.w3.org/2002/07/owl#> .\n\
              ex:connected a owl:SymmetricProperty, owl:TransitiveProperty .\n\
              ex:a ex:connected ex:b . ex:b ex:connected ex:c . ex:c ex:connected ex:d ."
                .to_vec(),
            RdfFormat::Turtle,
            None,
        )])
        .unwrap();
    let spill_dir = tempfile::tempdir().unwrap();
    let _guard = SpoolOptionsGuard::set(QuadRunOptions {
        max_run_quads: 4,
        max_block_rows: 4,
        max_merge_fan_in: 2,
        merge_io_buf_bytes: 4096,
        max_disk_bytes: None,
        temp_dir: Some(spill_dir.path().to_path_buf()),
    });
    let mut txn = store2.write();
    let snap = txn.base().clone();
    let exec = pool::Exec::admit(Some(1), None, None).unwrap();
    let d = derive(
        &exec,
        snap.clone(),
        &Profile::OwlRl,
        &Extras::default(),
        &[Id::DEFAULT_GRAPH],
        &ReasonOptions {
            threads: Some(1),
            ..Default::default()
        },
    )
    .unwrap();
    let w = write_full(
        &mut txn,
        &snap,
        &d,
        &ReasonOptions {
            threads: Some(1),
            ..Default::default()
        },
        None,
    )
    .unwrap();
    assert!(txn.has_staged_bulk_runs());
    assert!(txn.staged_bulk_quads().is_empty());
    let direct_parity = contract::verify_staged_txn_parity(
        &store2,
        &txn,
        &Profile::OwlRl,
        &Extras::default(),
        &Inputs::default(),
        w.inferred,
        Method::Full,
        None,
        &contract::ParityConfig {
            mode: contract::ParityMode::CompareAgainstBoundedFull,
            fail_on_mismatch: true,
            verify_zset: false,
            limits: contract::ParityLimits::default(),
            hook: None,
        },
    )
    .unwrap();
    assert!(
        direct_parity.passed,
        "direct staged-runs parity failed: {direct_parity:?}"
    );
    txn.discard_terms().unwrap();
    drop(txn);
}

#[test]
fn write_full_witness_validation_and_post_staging_rollback_no_term_leak() {
    let store = Store::in_memory(StoreOptions {
        bulk_threshold: 1,
        ..Default::default()
    });
    store
        .load(&[Source::from_bytes(
            b"<urn:a> <urn:p> <urn:b> .\n<urn:a> <urn:lit> \"hello\" .".to_vec(),
            RdfFormat::Turtle,
            None,
        )])
        .unwrap();
    // Rules that mint fresh IRIs, blank nodes (both literal `_:b0` and `makeSkolem`), and
    // a generalized triple (triggering the post-`write_full` warning push).
    let rules = Profile::Rules(
        "[mint: (?s <urn:p> ?o), makeSkolem(?sk, ?s) -> \
            (?s <urn:mintedPred> <urn:mintedObj>), \
            (_:b0 <urn:bnodePred> ?o), \
            (?sk <urn:skolemPred> ?o)]
         [gen: (?s <urn:lit> ?l) -> (?l <urn:genPred> ?s)]"
            .into(),
    );

    let probe_next_bnode = |s: &Store| -> Id {
        let mut txn = s.write();
        let id = txn.new_bnode();
        txn.discard_terms().unwrap();
        id
    };
    let bnode_baseline = probe_next_bnode(&store);

    // 1. `witnesses: Some(0)` fails cleanly before staging with zero leaked IRIs or bnodes.
    {
        let opts = ReasonOptions {
            threads: Some(1),
            witnesses: Some(0),
            ..Default::default()
        };
        let err =
            materialize(&store, &rules, &opts).expect_err("witnesses: Some(0) must be rejected");
        assert!(
            err.to_string().contains("maxWitnesses"),
            "unexpected error for witnesses=0: {err:#}"
        );
        let snap = store.snapshot();
        assert_eq!(inferred_count_raw(&store), 0);
        assert!(snap.lookup_iri(INFERRED_GRAPH).is_none());
        assert!(snap.lookup_iri("urn:mintedPred").is_none());
        assert!(snap.lookup_iri("urn:mintedObj").is_none());
        assert!(snap.lookup_iri("urn:bnodePred").is_none());
        assert!(snap.lookup_iri("urn:skolemPred").is_none());
        assert_eq!(
            probe_next_bnode(&store),
            bnode_baseline,
            "witnesses=0 must not advance or leak blank-node IDs"
        );
    }

    // 2. Failure AFTER `write_full` has interned fresh IRIs and blank nodes (e.g.
    //    cancellation fired right as `"recording witnesses"` starts, between `write_full`
    //    and `finish`) rolls back every interned term and blank-node ID via
    //    `txn.discard_terms()`.
    {
        let cancel = Arc::new(AtomicBool::new(false));
        let cancel_on_witness = cancel.clone();
        let saw_witness_stage = Arc::new(AtomicBool::new(false));
        let saw_witness_cb = saw_witness_stage.clone();
        let opts = ReasonOptions {
            threads: Some(1),
            witnesses: Some(1),
            cancel: Some(cancel),
            progress: Some(Arc::new(move |_f, msg| {
                if msg == "recording witnesses" {
                    saw_witness_cb.store(true, Ordering::Relaxed);
                    cancel_on_witness.store(true, Ordering::Relaxed);
                }
            })),
            ..Default::default()
        };
        let err = materialize(&store, &rules, &opts)
            .expect_err("cancellation during post-write_full witness build must fail");
        assert!(
            saw_witness_stage.load(Ordering::Relaxed),
            "test must reach witness stage after write_full staged terms"
        );
        assert!(err.to_string().contains("reasoning cancelled"), "{err:#}");
        let snap = store.snapshot();
        assert_eq!(inferred_count_raw(&store), 0);
        assert!(
            snap.lookup_iri(INFERRED_GRAPH).is_none(),
            "post-write_full failure must discard INFERRED_GRAPH"
        );
        assert!(
            snap.lookup_iri("urn:mintedPred").is_none(),
            "post-write_full failure must discard minted predicate IRI"
        );
        assert!(
            snap.lookup_iri("urn:mintedObj").is_none(),
            "post-write_full failure must discard minted object IRI"
        );
        assert!(
            snap.lookup_iri("urn:bnodePred").is_none(),
            "post-write_full failure must discard bnode predicate IRI"
        );
        assert!(
            snap.lookup_iri("urn:skolemPred").is_none(),
            "post-write_full failure must discard skolem predicate IRI"
        );
        assert_eq!(
            probe_next_bnode(&store),
            bnode_baseline,
            "post-write_full failure must roll back allocated blank-node IDs"
        );
    }
}

#[test]
fn write_full_small_block_codec_working_set_covers_measured_heap_peak() {
    use sparkles_core::builder::{
        QuadRunOptions, SortedQuadSpooler, compaction_working_set_bytes, replay_working_set_bytes,
    };

    let spill_dir = tempfile::tempdir().unwrap();
    let run_opts = QuadRunOptions {
        max_run_quads: 32,
        max_block_rows: 16,
        max_merge_fan_in: 2,
        merge_io_buf_bytes: 4096,
        max_disk_bytes: None,
        temp_dir: Some(spill_dir.path().to_path_buf()),
    };
    let codec_ws = compaction_working_set_bytes(16, 2, 4096);
    assert_eq!(run_opts.codec_working_set_bytes(), codec_ws);

    // 16-row blocks / fan-in 2 / 4 KiB I/O buffers must include the codec encoder working
    // set (at least the 16 KiB LZ4 hash search table, or zstd's larger context) on top of
    // the three 4 KiB I/O buffers and block scratch.
    assert!(
        codec_ws > 3 * 4096 + 16 * 1024,
        "16-row / fan-in 2 / 4 KiB codec working set ({codec_ws}) must include the 16 KiB LZ4 table"
    );

    let g = Id::from_i64(7).unwrap();
    let quads: Vec<[Id; 4]> = (0..256i64)
        .map(|i| {
            [
                Id::from_i64(i * 17 + 3).unwrap(),
                Id::from_i64(1).unwrap(),
                Id::from_i64(i * 29 + 11).unwrap(),
                g,
            ]
        })
        .collect();
    let buf_bytes = run_opts.max_run_quads * size_of::<[Id; 4]>();

    // Measure actual thread heap peak across spilling (8 runs -> multi-level fan-in 2
    // compaction) and finalization, plus replay.
    let (runs, spill_peak) = crate::alloc_probe::peak_of(|| {
        let mut spooler = SortedQuadSpooler::new(run_opts.clone());
        for &q in &quads {
            spooler.push(q).unwrap();
        }
        spooler.finish().unwrap()
    });
    assert!(runs.is_spilled());
    assert!(runs.run_count() <= 2);
    assert!(
        spill_peak <= buf_bytes + codec_ws,
        "measured spill/compaction heap peak ({spill_peak} B) exceeded accounted buf + codec working set ({} B)",
        buf_bytes + codec_ws
    );

    let replay_ws = runs.replay_working_set_bytes();
    assert_eq!(
        replay_ws,
        replay_working_set_bytes(16, runs.run_count(), 4096)
    );
    let (replayed_count, replay_peak) = crate::alloc_probe::peak_of(|| {
        let mut count = 0usize;
        for item in runs.iter().unwrap() {
            let _ = item.unwrap();
            count += 1;
        }
        count
    });
    assert_eq!(replayed_count, quads.len());
    assert!(
        replay_peak <= replay_ws,
        "measured replay heap peak ({replay_peak} B) exceeded accounted replay working set ({replay_ws} B)"
    );
    drop(runs);
    assert_eq!(dir_entries(spill_dir.path()), 0);
}

#[test]
fn write_full_parent_only_tight_budget_reserves_spill_headroom_and_succeeds() {
    use std::sync::atomic::{AtomicU64, Ordering};

    let min_codec_ws = sparkles_core::builder::compaction_working_set_bytes(1, 2, 4096);
    let tight_headroom = min_codec_ws + 24 * 1024;
    // Key regression invariant: remaining grant is strictly smaller than an unreserved
    // 1,024-quad (32 KiB) initial buffer plus `min_codec_ws`, so greedily allocating
    // 32 KiB before reserving spill headroom would exhaust the grant and fail.
    assert!(
        tight_headroom < 1024 * size_of::<[Id; 4]>() + min_codec_ws,
        "tight headroom ({tight_headroom}) must sit below 32 KiB + min_codec_ws ({})",
        1024 * size_of::<[Id; 4]>() + min_codec_ws
    );

    // Size the symmetric+transitive clique dynamically from `tight_headroom` so the derived
    // quad buffer exceeds `tight_headroom` (and therefore `min_codec_ws`) under both default
    // LZ4 (~29 KiB) and `--features zstd` (~1.2 MiB), guaranteeing genuine spill in case 1
    // and genuine `ParentRefused` in case 2.
    let mut nodes = 40usize;
    loop {
        let derived = (nodes * nodes - (nodes - 1)) as u128;
        let steady_bytes = (derived as usize).saturating_mul(size_of::<[Id; 4]>());
        if derived > 1024
            && steady_bytes > tight_headroom
            && in_memory_peak_quad_bytes(derived) > tight_headroom
        {
            break;
        }
        nodes += 1;
    }
    let mut ttl = String::from(
        "@prefix ex: <http://ex.org/> .\n\
         @prefix owl: <http://www.w3.org/2002/07/owl#> .\n\
         ex:connected a owl:SymmetricProperty, owl:TransitiveProperty .\n",
    );
    for i in 0..(nodes - 1) {
        ttl.push_str(&format!("ex:n{i} ex:connected ex:n{} .\n", i + 1));
    }

    let make_parent = || {
        let cap = Arc::new(AtomicU64::new(u64::MAX));
        let live = Arc::new(AtomicU64::new(0));
        let peak = Arc::new(AtomicU64::new(0));
        let cap_res = cap.clone();
        let live_res = live.clone();
        let peak_res = peak.clone();
        let live_rel = live.clone();
        let domain = sparkles_budget::MemoryDomain::new();
        let parent = domain.parent(
            move |bytes| {
                let limit = cap_res.load(Ordering::Acquire);
                let mut cur = live_res.load(Ordering::Acquire);
                loop {
                    let next = cur.saturating_add(bytes);
                    if next > limit {
                        return Err(sparkles_budget::ParentRefused::Limit {
                            limit,
                            requested: next,
                            scope: sparkles_budget::Scope::Work,
                        });
                    }
                    match live_res.compare_exchange_weak(
                        cur,
                        next,
                        Ordering::AcqRel,
                        Ordering::Acquire,
                    ) {
                        Ok(_) => {
                            peak_res.fetch_max(next, Ordering::Relaxed);
                            return Ok(());
                        }
                        Err(now) => cur = now,
                    }
                }
            },
            move |bytes| {
                live_rel.fetch_sub(bytes, Ordering::AcqRel);
            },
        );
        (parent, cap, live, peak)
    };

    // 1. Tight parent-only grant (`min_codec_ws + 24 KiB`) with derived quads strictly
    //    exceeding `tight_headroom` must reserve spill headroom up front, spill cleanly,
    //    and commit.
    {
        let store = Store::in_memory(StoreOptions {
            bulk_threshold: 4,
            ..Default::default()
        });
        store
            .load(&[Source::from_bytes(
                ttl.as_bytes().to_vec(),
                RdfFormat::Turtle,
                None,
            )])
            .unwrap();
        let (parent, cap, live, peak) = make_parent();
        let exec = pool::Exec::admit(Some(1), None, None).unwrap();
        let opts = ReasonOptions {
            max_memory: None,
            memory_parent: Some(parent),
            max_inferred: usize::MAX,
            threads: Some(1),
            ..Default::default()
        };
        let mut txn = store.write();
        let snap = txn.base().clone();
        let d = derive(
            &exec,
            snap.clone(),
            &Profile::OwlRl,
            &Extras::default(),
            &[Id::DEFAULT_GRAPH],
            &opts,
        )
        .unwrap();
        assert!(d.budget.has_parent());
        assert!(d.budget.local_limit().is_none());

        let expected_count = d.exact_derived_counts(None).unwrap().valid_rdf;
        assert!(
            expected_count > 1024,
            "test dataset must derive >1,024 distinct quads, got {expected_count}"
        );
        assert!(
            in_memory_peak_quad_bytes(expected_count) > tight_headroom,
            "derived quad peak ({}) must exceed tight headroom ({tight_headroom})",
            in_memory_peak_quad_bytes(expected_count)
        );

        // Pin any internal `d.budget` reservation slack so `write_full` sees exactly
        // `tight_headroom` bytes of remaining parent grant.
        let reserved_on_parent = live.load(Ordering::Acquire) as usize;
        let slack = reserved_on_parent.saturating_sub(d.budget.used());
        let _pin_slack = Held::try_new_exact(&d.budget, slack).unwrap();
        assert_eq!(d.budget.used(), reserved_on_parent);

        let tight_cap = (reserved_on_parent + tight_headroom) as u64;
        peak.store(reserved_on_parent as u64, Ordering::Release);
        cap.store(tight_cap, Ordering::Release);

        let _ = test_take_write_full_spool_stats();
        let w = write_full(&mut txn, &snap, &d, &opts, None)
            .expect("tight parent-only grant above min_codec_ws must spill and succeed");
        let stats = test_take_write_full_spool_stats().expect("spool stats recorded");
        assert!(stats.spilled, "tight parent-only grant must spill runs");
        assert_eq!(w.inferred as u128, expected_count);
        txn.commit().unwrap();

        assert_eq!(inferred_count_raw(&store) as u128, expected_count);
        assert!(
            peak.load(Ordering::Acquire) <= tight_cap,
            "parent peak {} exceeded tight cap {tight_cap}",
            peak.load(Ordering::Acquire)
        );
        drop(w);
        drop(_pin_slack);
        drop(d);
        assert_eq!(
            live.load(Ordering::Acquire),
            0,
            "parent credit must be fully released after commit"
        );
    }

    // 2. A parent-only grant strictly below `min_codec_ws` (and below in-memory size for
    //    >1,024 quads) must still fail cleanly with `ParentRefused` and roll back.
    {
        let store = Store::in_memory(StoreOptions {
            bulk_threshold: 4,
            ..Default::default()
        });
        store
            .load(&[Source::from_bytes(
                ttl.as_bytes().to_vec(),
                RdfFormat::Turtle,
                None,
            )])
            .unwrap();
        let (parent, cap, live, _peak) = make_parent();
        let exec = pool::Exec::admit(Some(1), None, None).unwrap();
        let opts = ReasonOptions {
            max_memory: None,
            memory_parent: Some(parent),
            max_inferred: usize::MAX,
            threads: Some(1),
            ..Default::default()
        };
        let mut txn = store.write();
        let snap = txn.base().clone();
        let d = derive(
            &exec,
            snap.clone(),
            &Profile::OwlRl,
            &Extras::default(),
            &[Id::DEFAULT_GRAPH],
            &opts,
        )
        .unwrap();
        let reserved_on_parent = live.load(Ordering::Acquire) as usize;
        let slack = reserved_on_parent.saturating_sub(d.budget.used());
        let _pin_slack = Held::try_new_exact(&d.budget, slack).unwrap();
        let too_small_cap = (reserved_on_parent + min_codec_ws.saturating_sub(1024)) as u64;
        cap.store(too_small_cap, Ordering::Release);

        let err = write_full(&mut txn, &snap, &d, &opts, None)
            .err()
            .expect("parent grant below min_codec_ws must refuse >1,024 quads");
        assert!(
            err.downcast_ref::<sparkles_budget::ParentRefused>()
                .is_some(),
            "expected ParentRefused, got {err:#}"
        );
        drop(txn);
        drop(_pin_slack);
        drop(d);
        assert_eq!(inferred_count_raw(&store), 0);
        assert!(store.snapshot().lookup_iri(INFERRED_GRAPH).is_none());
        assert_eq!(live.load(Ordering::Acquire), 0);
    }
}

#[test]
fn early_ratio_fallback_reports_the_abandoned_budget_peak() {
    let store = Store::in_memory(StoreOptions::default());
    let profile = Profile::Rules("[copy: (?s <urn:p> ?o) -> (?s <urn:q> ?o)]".into());
    let cache = Cache::default();
    let opts = ReasonOptions::default();
    let controls = contract::ContractControls {
        large_deletion_ratio_denom: Some(2),
        large_deletion_min_explicit: 1,
        ..Default::default()
    };
    let run = |since| {
        materialize_contract(
            &store,
            &profile,
            &Extras::default(),
            Incremental {
                since,
                cache: Some(&cache),
            },
            &opts,
            &controls,
        )
        .unwrap()
    };
    let edit = |op: &str| {
        sparkles_core::sparql::update::update(
            &store,
            &format!("{op} DATA {{ <urn:x> <urn:p> <urn:y> }}"),
            &Default::default(),
        )
        .unwrap()
    };
    edit("INSERT");
    let first = run(None);
    edit("DELETE");
    let result = run(Some(first.committed_epoch.commit));
    assert!(matches!(
        result.fallback_reason,
        Some(contract::FallbackReason::LargeDeletionRatio { .. })
    ));
    assert!(result.attempted_peak_bytes > 0);
    assert!(result.report.peak_bytes >= result.attempted_peak_bytes);
}
