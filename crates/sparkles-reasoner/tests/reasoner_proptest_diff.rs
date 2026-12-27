//! Shrinkable graph edits and query answers. PROPTEST_CASES overrides the PR count.

use oxrdf::{
    NamedNode, Term, Triple,
    vocab::{rdf, rdfs},
};
use proptest::prelude::*;
use sparkles_core::sparql::{QueryOptions, query};
use sparkles_core::store::Store;
use sparkles_reasoner::contract::{
    MaintainedDerivation, MaintenanceMode, MaintenanceRequest, ParityConfig, ReasonerMaintainer,
    TermTripleDelta, read_inferred_triples_typed,
};
use sparkles_reasoner::query::QueryReasoner;
use sparkles_reasoner::{Extras, GraphRef, Inputs, Method, Profile, thread_pool};
use std::collections::HashSet;

fn owl(local: &str) -> NamedNode {
    NamedNode::new_unchecked(format!("http://www.w3.org/2002/07/owl#{local}"))
}

fn node(i: usize) -> NamedNode {
    NamedNode::new_unchecked(format!("urn:test:{i}"))
}

// Individuals 0..4, classes 4..8 and properties 8..10 are disjoint.
fn fact() -> impl Strategy<Value = Triple> {
    prop_oneof![
        (4..8usize, 4..8usize).prop_map(|(a, b)| Triple::new(node(a), rdfs::SUB_CLASS_OF, node(b))),
        (8..10usize, 4..8usize, any::<bool>()).prop_map(|(p, c, range)| Triple::new(
            node(p),
            if range { rdfs::RANGE } else { rdfs::DOMAIN },
            node(c)
        )),
        (0..4usize, 4..8usize).prop_map(|(x, c)| Triple::new(node(x), rdf::TYPE, node(c))),
        (0..4usize, 8..10usize, 0..4usize).prop_map(|(x, p, y)| Triple::new(
            node(x),
            node(p),
            node(y)
        )),
    ]
}

fn apply(store: &Store, added: Vec<Triple>, removed: Vec<Triple>) {
    TermTripleDelta { added, removed }
        .apply_to_graph(store, &GraphRef::Default)
        .unwrap();
}

fn check_edits(profile: Profile, initial: &[Triple], edits: &[Triple]) {
    let mut arms = [1, 3].map(|threads| {
        let maintainer =
            ReasonerMaintainer::new(profile.clone(), Extras::default(), Inputs::default())
                .with_execution(Some(thread_pool(threads).unwrap()), Some(threads));
        (Store::in_memory(Default::default()), maintainer, threads)
    });
    let mut base = HashSet::new();
    let mut previous = HashSet::new();
    for (step, batch) in std::iter::once(initial).chain(edits.chunks(1)).enumerate() {
        let mut added = vec![];
        let mut removed = vec![];
        for t in batch {
            if base.insert(t.clone()) {
                added.push(t.clone());
            } else if step != 0 {
                base.remove(t);
                removed.push(t.clone());
            }
        }
        let request = MaintenanceRequest {
            mode: if step == 0 {
                MaintenanceMode::PinnedFullRecompute
            } else {
                MaintenanceMode::IncrementalOnly
            },
            parity: ParityConfig::compare_against_full(),
            ..Default::default()
        };
        let [mut closure, parallel] = arms.each_mut().map(|(store, maintainer, threads)| {
            apply(store, added.clone(), removed.clone());
            let report = maintainer.maintain(store, &request).unwrap();
            assert_eq!(
                report.executed_method,
                if step == 0 {
                    Method::Full
                } else {
                    Method::Incremental
                }
            );
            assert_eq!(report.budget.threads, *threads);
            assert!(report.parity.unwrap().passed);
            read_inferred_triples_typed(&store.snapshot()).unwrap()
        });
        assert_eq!(closure, parallel, "{profile:?}, step {step}");
        // Promoting an inferred triple to explicit removes it from the inferred graph.
        closure.extend(base.iter().cloned());
        if removed.is_empty() {
            assert!(
                previous.is_subset(&closure),
                "{profile:?}, insertion {added:?}"
            );
        } else {
            assert!(
                closure.is_subset(&previous),
                "{profile:?}, deletion {removed:?}"
            );
        }
        previous = closure;
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(8))]

    #[test]
    fn incremental_closure(
        extra in prop::collection::vec(fact(), 0..7),
        changes in prop::collection::vec(fact(), 1..5),
        remove in 0..10usize,
        peer in 1..4usize,
    ) {
        let mut initial = vec![
            Triple::new(node(4), rdfs::SUB_CLASS_OF, node(5)),
            Triple::new(node(8), rdfs::DOMAIN, node(4)),
            Triple::new(node(8), rdfs::RANGE, node(6)),
            Triple::new(node(8), rdf::TYPE, owl("TransitiveProperty")),
            Triple::new(node(9), rdf::TYPE, owl("FunctionalProperty")),
            Triple::new(node(8), owl("inverseOf"), node(9)),
            Triple::new(node(0), owl("sameAs"), node(peer)),
            Triple::new(node(0), node(8), node(1)),
            Triple::new(node(1), node(8), node(2)),
            Triple::new(node(3), node(8), node(2)),
        ];
        initial.extend(extra);
        // Remove and restore an existing fact before toggling the generated ones.
        let mut edits = vec![initial[remove].clone(); 2];
        edits.extend(changes);
        for profile in [Profile::OwlRl, Profile::Rdfs] {
            check_edits(profile, &initial, &edits);
        }
    }

    #[test]
    fn ql_type_query(
        extra in prop::collection::vec(fact(), 0..12),
        target in 4..8usize,
    ) {
        // On this positive QL fragment the RL closure is an independent reference.
        let mut graph = vec![
            Triple::new(node(0), node(8), node(1)),
            Triple::new(node(8), rdfs::DOMAIN, node(4)),
            Triple::new(node(4), rdfs::SUB_CLASS_OF, node(5)),
        ];
        // Keep the seeded domain and superclass types inferred even when extra
        // contains an explicit assertion for the same individual.
        let inferred = [4, 5].map(|c| Triple::new(node(0), rdf::TYPE, node(c)));
        graph.extend(extra.into_iter().filter(|t| !inferred.contains(t)));
        graph.extend((4..8).map(|c| Triple::new(node(c), rdf::TYPE, owl("Class"))));
        graph.extend((8..10).map(|p| Triple::new(node(p), rdf::TYPE, owl("ObjectProperty"))));
        let store = Store::in_memory(Default::default());
        apply(&store, graph.clone(), vec![]);
        let reasoner = QueryReasoner::new(Profile::OwlQl, &Extras::default(), Inputs::default()).unwrap();
        let options = QueryOptions { reasoning: Some(reasoner.provider()), no_cache: true, ..Default::default() };
        let mut answers = vec![];
        for class in (4..8).filter(|&c| c == 5 || c == target) {
            let result = query(store.snapshot(), &format!("SELECT DISTINCT ?x WHERE {{ ?x a {} }}", node(class)), &options).unwrap();
            prop_assert_eq!(result.reasoning().unwrap().report.tables, 0, "derived class {}", class);
            let got: HashSet<_> = result.rows().unwrap().iter().map(|r| r.values()[0].clone().unwrap()).collect();
            if class == 5 {
                prop_assert!(got.contains(&Term::from(node(0))));
            }
            answers.push((class, got));
        }
        sparkles_reasoner::materialize(&store, &Profile::OwlRl, &Default::default()).unwrap();
        graph.extend(read_inferred_triples_typed(&store.snapshot()).unwrap());
        for (class, got) in answers {
            let expected = (0..4).filter(|&x| graph.contains(&Triple::new(node(x), rdf::TYPE, node(class))))
                .map(|x| node(x).into()).collect::<HashSet<_>>();
            prop_assert_eq!(got, expected, "class {}", class);
        }
    }
}
