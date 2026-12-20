use sparkles_core::access::{GraphAccess, Graphs};
use sparkles_core::id::Id;
use sparkles_core::index::Perm;
use sparkles_core::io::{RdfFormat, Source};
use sparkles_core::sparql::{QueryOptions, query};
use sparkles_core::store::{Store, StoreOptions};
use sparkles_reasoner::{
    Cache, Extras, INFERRED_GRAPH, Incremental, Inputs, Method, Profile, ReasonOptions, Storage,
    clear, infer, materialize, materialize_incremental, query::QueryReasoner,
};
use std::collections::BTreeSet;

const SAME: &str = "http://www.w3.org/2002/07/owl#sameAs";
fn load(store: &Store, data: &str) {
    let data = format!(
        "@prefix : <urn:ex:> . @prefix owl: <http://www.w3.org/2002/07/owl#> . @prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> . {data}"
    );
    store
        .load(&[Source::from_bytes(
            data.into_bytes(),
            RdfFormat::Turtle,
            None,
        )])
        .unwrap();
}
fn opts() -> ReasonOptions {
    ReasonOptions {
        storage: Storage::Layer,
        ..Default::default()
    }
}
fn verify(store: &Store) {
    let snap = store.snapshot();
    let graph = snap.lookup_iri(INFERRED_GRAPH).unwrap();
    let (expected, _) = infer(
        snap.clone(),
        &Profile::OwlRl,
        &ReasonOptions {
            closure_operators: false,
            ..Default::default()
        },
    )
    .unwrap();
    let expected: BTreeSet<_> = expected
        .into_iter()
        .map(|t| {
            [
                snap.lookup_term(&t.subject.into()).unwrap(),
                snap.lookup_term(&t.predicate.into()).unwrap(),
                snap.lookup_term(&t.object).unwrap(),
                graph,
            ]
        })
        .collect();
    assert_eq!(snap.derived_layer().unwrap().len(), expected.len() as u64);
    for p in Perm::ALL {
        let keys = snap.scan_keys(p, &[]).unwrap();
        assert!(keys.windows(2).all(|k| k[0] < k[1]), "{p:?}");
        let got: BTreeSet<_> = keys
            .iter()
            .map(|k| p.to_quad(k))
            .filter(|q| q[3] == graph)
            .collect();
        assert_eq!(got, expected, "{p:?}");
        for width in 0..=4 {
            let mut counts = std::collections::BTreeMap::new();
            for key in &keys {
                *counts.entry(&key[..width]).or_insert(0u64) += 1;
            }
            for (prefix, n) in counts {
                assert_eq!(snap.count(p, prefix).unwrap(), n, "{p:?} {prefix:?}");
            }
        }
        for q in &expected {
            assert!(snap.contains(q).unwrap());
        }
    }
}
#[test]
fn reopen_clear_clone_and_refuse_future_versions() {
    let dir = tempfile::tempdir().unwrap();
    let open = || Store::open(dir.path(), StoreOptions::default());
    let store = open().unwrap();
    load(
        &store,
        ":a owl:sameAs :b . :b owl:sameAs :c . :p owl:sameAs :q . :a :p :b . :b :q :c . :a owl:sameAs :a .",
    );
    let base = store.snapshot().len();
    let run = materialize(&store, &Profile::OwlRl, &opts()).unwrap();
    let receipt = run.receipt.unwrap();
    assert_eq!(receipt.commit.inserted, 0);
    assert_eq!(receipt.commit.quads, base);
    verify(&store);
    let (clone, _) = store
        .clone_to_memory(&Default::default(), Default::default())
        .unwrap();
    assert_eq!(clone.snapshot().len(), base);
    assert!(clone.snapshot().derived_layer().is_none());
    drop(store);
    let store = open().unwrap();
    verify(&store);
    let old = store.snapshot();
    let g = old.lookup_iri(INFERRED_GRAPH).unwrap();
    let a = old.lookup_iri("urn:ex:a").unwrap();
    assert!(store.write().insert([a, a, a, g]).is_err());
    let masked = GraphAccess::graphs(Graphs::none(), Graphs::none())
        .masked(&old)
        .unwrap();
    assert!(masked.derived_layer().is_none());
    assert_eq!(masked.count(Perm::Gspo, &[g.0]).unwrap(), 0);
    assert_eq!(clear(&store).unwrap(), run.inferred);
    assert!(store.snapshot().derived_layer().is_none());
    assert!(old.derived_layer().is_some());
    assert_eq!(store.snapshot().len(), base);
    let seq = materialize(&store, &Profile::OwlRl, &opts())
        .unwrap()
        .receipt
        .unwrap()
        .commit
        .seq;
    drop(old);
    drop(store);
    let file = dir.path().join(format!("derived-{seq}.bin"));
    let mut data = std::fs::read(&file).unwrap();
    data[6] = b'9';
    std::fs::write(file, data).unwrap();
    assert!(
        open()
            .err()
            .unwrap()
            .to_string()
            .contains("unknown derived layer version")
    );
}

#[test]
fn incremental_split_merge_and_ordinary_deletion() {
    let store = Store::in_memory(Default::default());
    load(
        &store,
        ":a owl:sameAs :b . :b owl:sameAs :c . :a :p :v . :p rdfs:domain :Dom .",
    );
    let cache = Cache::default();
    let run = |since| {
        materialize_incremental(
            &store,
            &Profile::OwlRl,
            &Extras::default(),
            Incremental {
                since,
                cache: Some(&cache),
            },
            &opts(),
        )
        .unwrap()
    };
    let mut last = run(None);
    verify(&store);
    for (add, triple) in [
        (false, ["urn:ex:b", SAME, "urn:ex:c"]),
        (true, ["urn:ex:c", "urn:ex:p", "urn:ex:v"]),
        (true, ["urn:ex:b", SAME, "urn:ex:c"]),
        (false, ["urn:ex:a", "urn:ex:p", "urn:ex:v"]),
    ] {
        let snap = store.snapshot();
        let [s, p, o] = triple.map(|i| snap.lookup_iri(i).unwrap());
        let mut tx = store.write();
        let q = [s, p, o, Id::DEFAULT_GRAPH];
        assert!(if add { tx.insert(q) } else { tx.delete(q) }.unwrap());
        tx.commit().unwrap();
        last = run(Some(last.receipt.unwrap().commit.seq));
        assert_eq!(last.method, Method::Incremental, "{:?}", last.fallback);
        verify(&store);
    }
}

#[test]
fn large_clique_bound_demand_and_layer_stay_compact() {
    let store = Store::in_memory(Default::default());
    let mut data = String::from(":n0 :p :n1 . ");
    for i in 0..1000 {
        data.push_str(&format!(":n{i} owl:sameAs :n{} . ", i + 1));
    }
    load(&store, &data);
    let reasoner = QueryReasoner::new(Profile::OwlRl, &Extras::default(), Inputs::default())
        .unwrap()
        .with_max_derived(4096);
    let demand = QueryOptions {
        reasoning: Some(reasoner.provider()),
        ..Default::default()
    };
    let pattern = "SELECT ?x { <urn:ex:n1000> <urn:ex:p> ?x }";
    assert_eq!(
        query(store.snapshot(), pattern, &demand)
            .unwrap()
            .rows()
            .unwrap()
            .len(),
        1001
    );
    let cache = Cache::new(4096);
    let refresh = |since| {
        materialize_incremental(
            &store,
            &Profile::OwlRl,
            &Extras::default(),
            Incremental {
                since,
                cache: Some(&cache),
            },
            &ReasonOptions {
                max_inferred: 4096,
                max_memory: Some(32 << 20),
                ..opts()
            },
        )
        .unwrap()
    };
    let run = refresh(None);
    assert!(run.inferred > 2_000_000);
    let snap = store.snapshot();
    assert!(snap.derived_layer().unwrap().canonical_len() < 500);
    let read = QueryOptions {
        default_graph_extra: vec![INFERRED_GRAPH.into()],
        ..Default::default()
    };
    assert_eq!(
        query(snap.clone(), pattern, &read)
            .unwrap()
            .rows()
            .unwrap()
            .len(),
        1001
    );
    let pattern = "SELECT ?x { GRAPH <urn:x-sparkles:inferred> { <urn:ex:n1000> <http://www.w3.org/2002/07/owl#sameAs> ?x } }";
    assert_eq!(
        query(snap.clone(), pattern, &read)
            .unwrap()
            .rows()
            .unwrap()
            .len(),
        1000
    );
    let [a, same, b, x, y] = [
        "urn:ex:n499",
        SAME,
        "urn:ex:n500",
        "urn:ex:n0",
        "urn:ex:n1000",
    ]
    .map(|s| snap.lookup_iri(s).unwrap());
    let g = snap.lookup_iri(INFERRED_GRAPH).unwrap();
    let mut seq = run.receipt.unwrap().commit.seq;
    for merge in [false, true] {
        let mut tx = store.write();
        let q = [a, same, b, Id::DEFAULT_GRAPH];
        assert!(if merge { tx.insert(q) } else { tx.delete(q) }.unwrap());
        tx.commit().unwrap();
        assert!(store.snapshot().derived_layer().is_none());
        let run = refresh(Some(seq));
        assert_eq!(run.method, Method::Incremental, "{:?}", run.fallback);
        seq = run.receipt.unwrap().commit.seq;
        let now = store.snapshot();
        assert_eq!(now.contains(&[x, same, y, g]).unwrap(), merge);
        assert_eq!(now.contains(&[y, same, x, g]).unwrap(), merge);
        assert!(now.derived_layer().unwrap().canonical_len() < 500);
    }
}

#[test]
fn explanation_and_failed_refresh_preserve_the_layer() {
    use sparkles_reasoner::explain::{ExplainInput, ExplainOptions, Explained, explain};
    let store = Store::in_memory(Default::default());
    load(&store, ":a owl:sameAs :b . :b owl:sameAs :c . :a :p :v .");
    materialize(&store, &Profile::OwlRl, &opts()).unwrap();
    let snap = store.snapshot();
    let target = ["c", "p", "v"]
        .map(|s| oxrdf::Term::NamedNode(oxrdf::NamedNode::new_unchecked(format!("urn:ex:{s}"))));
    let proof = explain(
        &ExplainInput {
            snap: snap.clone(),
            profile: &Profile::OwlRl,
            extras: &Extras::default(),
            inputs: &[Id::DEFAULT_GRAPH],
            inferred: snap.lookup_iri(INFERRED_GRAPH),
        },
        &target,
        &ExplainOptions::default(),
    )
    .unwrap();
    assert!(matches!(proof,Explained::Found{trees,..} if !trees.is_empty()));
    for options in [
        ReasonOptions {
            max_memory: Some(1),
            ..opts()
        },
        ReasonOptions {
            cancel: Some(std::sync::Arc::new(std::sync::atomic::AtomicBool::new(
                true,
            ))),
            ..opts()
        },
    ] {
        assert!(materialize(&store, &Profile::OwlRl, &options).is_err());
        assert_eq!(store.snapshot().commit, snap.commit);
        assert!(store.snapshot().derived_layer().is_some());
    }
}

#[test]
fn immediate_propagation_converges_on_a_cycle_and_honours_the_limit() {
    let store = Store::in_memory(Default::default());
    load(&store, ":s :p :o .");
    let profile=Profile::Rules("[pq: (?s <urn:ex:p> ?o) -> (?s <urn:ex:q> ?o)] [qr: (?s <urn:ex:q> ?o) -> (?s <urn:ex:r> ?o)] [rp: (?s <urn:ex:r> ?o) -> (?s <urn:ex:p> ?o)]".into());
    assert!(
        materialize(
            &store,
            &profile,
            &ReasonOptions {
                max_inferred: 1,
                ..opts()
            }
        )
        .is_err()
    );
    assert!(store.snapshot().derived_layer().is_none());
    let used = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let flag = used.clone();
    let options = ReasonOptions {
        progress: Some(std::sync::Arc::new(move |_, msg| {
            if msg == "propagating single-atom rules" {
                flag.store(true, std::sync::atomic::Ordering::SeqCst)
            }
        })),
        ..opts()
    };
    assert_eq!(materialize(&store, &profile, &options).unwrap().inferred, 2);
    assert!(used.load(std::sync::atomic::Ordering::SeqCst));
}

#[test]
fn reflexive_rl_exposes_resource_diagonals_on_both_paths() {
    let store = Store::in_memory(Default::default());
    load(
        &store,
        ":a owl:sameAs :b . :b owl:sameAs :c . :a :p :v . :v :q 1 .",
    );
    let profile = Profile::owl_rl_reflexive();
    let demand =
        QueryReasoner::new(profile.clone(), &Extras::default(), Inputs::default()).unwrap();
    let pattern = "SELECT ?x { <urn:ex:c> <http://www.w3.org/2002/07/owl#sameAs> ?x }";
    let result = query(
        store.snapshot(),
        pattern,
        &QueryOptions {
            reasoning: Some(demand.provider()),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(result.rows().unwrap().len(), 3);
    materialize(&store, &profile, &opts()).unwrap();
    let snap = store.snapshot();
    let same = snap.lookup_iri(SAME).unwrap();
    let g = snap.lookup_iri(INFERRED_GRAPH).unwrap();
    for local in ["a", "b", "c", "p", "v", "q"] {
        let x = snap.lookup_iri(&format!("urn:ex:{local}")).unwrap();
        assert!(snap.contains(&[x, same, x, g]).unwrap(), "{local}");
    }
}

#[test]
fn a_hidden_bridge_cannot_connect_visible_terms() {
    use sparkles_core::access::GraphRule;
    use sparkles_reasoner::GraphRef;
    let store = Store::in_memory(Default::default());
    load(&store, ":a owl:sameAs :b . :b owl:sameAs :c . :a :p :v .");
    store
        .load(&[Source::from_bytes(
            format!("GRAPH <urn:hidden> {{ <urn:ex:c> <{SAME}> <urn:ex:d> }}").into_bytes(),
            RdfFormat::TriG,
            None,
        )])
        .unwrap();
    let inputs = Inputs {
        data_graphs: vec![GraphRef::Default, GraphRef::Named("urn:hidden".into())],
        ..Default::default()
    };
    materialize(
        &store,
        &Profile::OwlRl,
        &ReasonOptions {
            inputs: inputs.clone(),
            ..opts()
        },
    )
    .unwrap();
    let demand = QueryReasoner::new(Profile::OwlRl, &Extras::default(), inputs).unwrap();
    let access = GraphAccess::graphs(
        Graphs::Only(GraphRule::new(["default", INFERRED_GRAPH], &[])),
        Graphs::none(),
    );
    let pattern = "SELECT ?x { <urn:ex:d> <urn:ex:p> ?x }";
    for reasoning in [None, Some(demand.provider())] {
        let mut options = QueryOptions {
            reasoning,
            default_graph_extra: vec![INFERRED_GRAPH.into()],
            ..Default::default()
        };
        assert_eq!(
            query(store.snapshot(), pattern, &options)
                .unwrap()
                .rows()
                .unwrap()
                .len(),
            1
        );
        options.graphs = Some(std::sync::Arc::new(access.clone()));
        assert!(
            query(store.snapshot(), pattern, &options)
                .unwrap()
                .rows()
                .unwrap()
                .is_empty()
        );
    }
}

#[test]
fn triple_restrictions_hide_class_membership_even_with_inference_graph_allowed() {
    use sparkles_core::access::{Caller, Limits, Protection, Rule, TripleRules};
    use std::sync::Arc;
    let store = Store::in_memory(Default::default());
    load(&store, ":a owl:sameAs :b . :b owl:sameAs :c . :a :p :v .");
    materialize(&store, &Profile::OwlRl, &opts()).unwrap();
    let access = Arc::new(GraphAccess::with_triples(
        Graphs::All,
        Graphs::none(),
        TripleRules {
            rules: vec![Rule {
                protection: Arc::new(Protection {
                    name: "hidden equality".into(),
                    predicates: Some(vec![SAME.into()]),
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
    ));
    let qr = QueryReasoner::new(Profile::OwlRl, &Extras::default(), Inputs::default()).unwrap();
    let pattern = "SELECT ?x { <urn:ex:c> <urn:ex:p> ?x }";
    for reasoning in [None, Some(qr.provider())] {
        let options = QueryOptions {
            reasoning,
            graphs: Some(access.clone()),
            default_graph_extra: vec![INFERRED_GRAPH.into()],
            ..Default::default()
        };
        assert!(
            query(store.snapshot(), pattern, &options)
                .unwrap()
                .rows()
                .unwrap()
                .is_empty()
        );
    }
}

#[test]
fn compaction_never_imports_the_layer_into_the_new_generation() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path(), Default::default()).unwrap();
    load(&store, ":a owl:sameAs :b . :b owl:sameAs :c . :a :p :v .");
    let base = store.snapshot().len();
    materialize(&store, &Profile::OwlRl, &opts()).unwrap();
    let pinned = store.snapshot();
    store.compact().unwrap();
    let current = store.snapshot();
    assert_eq!(current.asserted().count(Perm::Spo, &[]).unwrap(), base);
    assert_eq!(current.len(), base);
    assert!(pinned.derived_layer().is_some());
    materialize(&store, &Profile::OwlRl, &opts()).unwrap();
    verify(&store);
}

#[test]
fn a_functional_property_merges_and_splits_on_ordinary_edits() {
    let store = Store::in_memory(Default::default());
    load(
        &store,
        ":p a owl:FunctionalProperty . :s :p :a, :b . :b owl:sameAs :c . :a :q :v .",
    );
    let cache = Cache::default();
    let update = |since| {
        materialize_incremental(
            &store,
            &Profile::OwlRl,
            &Extras::default(),
            Incremental {
                since,
                cache: Some(&cache),
            },
            &opts(),
        )
        .unwrap()
    };
    let mut result = update(None);
    verify(&store);
    for merge in [false, true] {
        let snap = store.snapshot();
        let [s, p, b] = ["urn:ex:s", "urn:ex:p", "urn:ex:b"].map(|x| snap.lookup_iri(x).unwrap());
        let mut tx = store.write();
        let q = [s, p, b, Id::DEFAULT_GRAPH];
        assert!(if merge { tx.insert(q) } else { tx.delete(q) }.unwrap());
        tx.commit().unwrap();
        result = update(Some(result.receipt.unwrap().commit.seq));
        assert_eq!(result.method, Method::Incremental, "{:?}", result.fallback);
        assert_eq!(
            store
                .snapshot()
                .derived_layer()
                .unwrap()
                .class_sizes()
                .max(),
            Some(if merge { 3 } else { 2 })
        );
        verify(&store);
    }
}

#[test]
fn a_bulk_load_cannot_copy_or_overwrite_the_virtual_graph() {
    let store = Store::in_memory(StoreOptions {
        bulk_threshold: 1,
        ..Default::default()
    });
    load(&store, ":a owl:sameAs :b . :a :p :v .");
    materialize(&store, &Profile::OwlRl, &opts()).unwrap();
    let snap = store.snapshot();
    let src = Source::from_bytes(
        format!(
            "GRAPH <{INFERRED_GRAPH}> {{ <urn:s> <urn:p> <urn:o> . <urn:s> <urn:p> <urn:x> . }}"
        )
        .into_bytes(),
        RdfFormat::TriG,
        None,
    );
    assert!(store.load(&[src]).is_err());
    assert_eq!(store.snapshot().commit, snap.commit);
    load(&store, ":more :p :v . :end :p :v .");
    let current = store.snapshot();
    assert!(current.derived_layer().is_none());
    assert_eq!(current.count(Perm::Spo, &[]).unwrap(), 4);
}

#[test]
fn diagnostics_see_all_three_equality_conflicts_through_the_layer() {
    use sparkles_reasoner::diagnostics::{DiagnoseOptions, diagnose};
    let store = Store::in_memory(Default::default());
    load(
        &store,
        ":a owl:sameAs :b . :b owl:sameAs :c . :a owl:differentFrom :c .
        :list1 a owl:AllDifferent ; owl:members (:a :other :c) .
        :list2 a owl:AllDifferent ; owl:distinctMembers (:a :other :c) .",
    );
    materialize(&store, &Profile::OwlRl, &opts()).unwrap();
    let report = diagnose(
        store.snapshot(),
        &DiagnoseOptions {
            inferences: true,
            ..Default::default()
        },
    )
    .unwrap();
    let found: BTreeSet<_> = report.findings.iter().map(|finding| finding.rule).collect();
    for name in ["eq-diff1", "eq-diff2", "eq-diff3"] {
        assert!(found.contains(name), "{name}: {found:?}");
    }
}
