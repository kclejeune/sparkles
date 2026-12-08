//! Tests for `write_full`'s empty-`old` fast path and conditional early `d.graph` release.
use super::*;
use oxrdf::{Literal, NamedNode, Term};
use sparkles_core::io::{RdfFormat, Source};
use sparkles_core::store::{Store, StoreOptions};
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
