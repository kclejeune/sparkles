use super::*;
use sparkles_core::Error;
use sparkles_core::guard::WriteOptions;
use sparkles_core::io::{RdfFormat, Source};
use sparkles_core::sparql::{QueryOptions, update::update};
use sparkles_core::store::{Store, StoreOptions};
use std::fmt::Write as _;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

fn fixture(ttl: &str) -> (Store, Arc<Snapshot>, Plan) {
    let store = Store::in_memory(StoreOptions::default());
    store
        .load(&[Source::from_bytes(
            format!("@prefix ex: <http://ex.org/> .\n{ttl}").into_bytes(),
            RdfFormat::Turtle,
            None,
        )])
        .unwrap();
    let snap = store.snapshot();
    let schema = crate::Schema::parse_shexc(
        "PREFIX ex: <http://ex.org/> ex:S { ex:p @ex:S * ; ex:q @ex:S * ; ^ex:r @ex:S * }",
        None,
    )
    .unwrap();
    let compiled = crate::compile(&schema, &crate::NoImports).unwrap();
    let plan = Plan::new(
        compiled.ir(),
        &ShapeMap(Vec::new()),
        &WriteOptions::default(),
    )
    .unwrap();
    (store, snap, plan)
}

fn id(snap: &Snapshot, local: &str) -> Id {
    snap.lookup_iri(&format!("http://ex.org/{local}")).unwrap()
}

#[test]
fn i15_hub_stops_at_first_unadmitted_node() {
    let mut ttl = String::new();
    for i in 0..1_000 {
        writeln!(ttl, "ex:n{i} ex:p ex:hub .").unwrap();
    }
    let (_, snap, plan) = fixture(&ttl);
    let data = DataGraph::new(snap.clone(), None, &[], &[]).unwrap();
    let hub = id(&snap, "hub");
    let mut walk = Walk::new(3, 1_100, &|| Ok(()));
    assert_eq!(walk.admit(hub), Some(true));
    let mut readers = Vec::new();
    assert!(
        !walk
            .expand(
                &plan.resolve(&snap, &|| Ok(())).unwrap(),
                [Some(&data), None],
                vec![hub],
                |node| readers.push(node),
            )
            .unwrap()
    );
    assert_eq!(readers.len(), 2);
    assert_eq!(walk.seen.len(), 3);
    assert_eq!(walk.edges_left, 1_097);
}

#[test]
fn i15_duplicate_readers_consume_edge_allowance_without_growing_region() {
    let (_, snap, plan) = fixture("ex:reader ex:p ex:hub ; ex:q ex:hub .");
    let data = DataGraph::new(snap.clone(), None, &[], &[]).unwrap();
    let hub = id(&snap, "hub");
    for (limit, complete) in [(1, false), (2, true)] {
        let mut walk = Walk::new(2, limit, &|| Ok(()));
        assert_eq!(walk.admit(hub), Some(true));
        let mut readers = Vec::new();
        assert_eq!(
            walk.expand(
                &plan.resolve(&snap, &|| Ok(())).unwrap(),
                [Some(&data), None],
                vec![hub],
                |node| readers.push(node),
            )
            .unwrap(),
            complete
        );
        assert_eq!(readers, vec![id(&snap, "reader")]);
        assert_eq!(walk.edges_left, 0);
    }
}

#[test]
fn i15_conservative_discovery_covers_deleted_forward_and_inverse_arcs() {
    let (store, base, plan) =
        fixture("ex:reader ex:p ex:hub . ex:hub ex:r ex:inverse ; ex:q ex:other .");
    update(
        &store,
        "PREFIX ex: <http://ex.org/> DELETE DATA { ex:reader ex:p ex:hub . ex:hub ex:r ex:inverse }",
        &QueryOptions::default(),
    )
    .unwrap();
    let view = store.snapshot();
    let pre = DataGraph::new(base, None, &[], &[]).unwrap();
    let post = DataGraph::new(view.clone(), None, &[], &[]).unwrap();
    let find = |states| {
        let mut walk = Walk::new(3, 2, &|| Ok(()));
        assert!(
            walk.affected(
                &plan.resolve(&view, &|| Ok(())).unwrap(),
                states,
                vec![id(&view, "hub")],
            )
            .unwrap()
        );
        walk.admitted().iter().copied().collect::<Vec<_>>()
    };
    assert_eq!(find([Some(&post), None]), vec![id(&view, "hub")]);
    let mut expected = ["hub", "reader", "inverse"].map(|n| id(&view, n));
    expected.sort_unstable();
    assert_eq!(find([Some(&post), Some(&pre)]), expected);
}

#[test]
fn hub_insertions_and_deletions_charge_each_state_but_admit_each_reader_once() {
    const DEGREE: usize = 512;
    let (store, before, plan) = fixture("ex:stable ex:p ex:hub .");
    let mut arcs = String::new();
    for i in 0..DEGREE {
        writeln!(arcs, "ex:n{i} ex:p ex:hub . ex:hub ex:r ex:n{i} .").unwrap();
    }
    let mut previous = before;
    for change in ["INSERT", "DELETE"] {
        update(
            &store,
            &format!("PREFIX ex: <http://ex.org/> {change} DATA {{ {arcs} }}"),
            &QueryOptions::default(),
        )
        .unwrap();
        let current = store.snapshot();
        let pre = DataGraph::new(previous, None, &[], &[]).unwrap();
        let post = DataGraph::new(current.clone(), None, &[], &[]).unwrap();
        let resolved = plan.resolve(&current, &|| Ok(())).unwrap();
        let hub = id(&current, "hub");
        // Each reader occurs in both directions in one state. The stable edge
        // occurs once in each state. The root also occupies a node slot.
        let nodes = DEGREE + 2;
        let edges = DEGREE * 2 + 2;
        for (n, e, complete) in [
            (nodes, edges, true),
            (nodes - 1, edges, false),
            (nodes, edges - 1, false),
        ] {
            let mut walk = Walk::new(n, e, &|| Ok(()));
            let region = walk
                .affected(&resolved, [Some(&post), Some(&pre)], vec![hub])
                .unwrap();
            assert_eq!(region, complete, "{change} {n} {e}");
            if region {
                assert_eq!(walk.admitted().len(), nodes);
                assert_eq!(walk.edges_left, 0);
            }
        }
        previous = current;
    }
}

#[test]
fn i15_stop_during_reader_scan_returns_cancellation() {
    let (_, snap, plan) = fixture("ex:a ex:p ex:hub . ex:b ex:p ex:hub .");
    let data = DataGraph::new(snap.clone(), None, &[], &[]).unwrap();
    let hub = id(&snap, "hub");
    let cancel = Arc::new(AtomicBool::new(false));
    let opts = WriteOptions {
        cancel: Some(cancel.clone()),
        ..Default::default()
    };
    let check = || opts.check();
    let mut walk = Walk::new(3, 2, &check);
    assert_eq!(walk.admit(hub), Some(true));
    let result = walk.expand(
        &plan.resolve(&snap, &|| Ok(())).unwrap(),
        [Some(&data), None],
        vec![hub],
        |_| cancel.store(true, Ordering::Relaxed),
    );
    assert!(matches!(result, Err(Error::Cancelled)));
    assert_eq!(walk.seen.len(), 2);
}

#[test]
fn i15_r2_direct_admission_stops_consuming_the_log() {
    let (_, snap, plan) = fixture("ex:a ex:p ex:hub . ex:b ex:p ex:hub . ex:c ex:p ex:hub .");
    let predicate = id(&snap, "p");
    let hub = id(&snap, "hub");
    let consumed = std::cell::Cell::new(0);
    let rows = ["a", "a", "b", "c", "a"].into_iter().map(|node| {
        consumed.set(consumed.get() + 1);
        [id(&snap, node), predicate, hub, Id::DEFAULT_GRAPH]
    });
    let mut walk = Walk::new(2, 0, &|| Ok(()));
    assert!(
        walk.direct(&plan.resolve(&snap, &|| Ok(())).unwrap(), rows, |_| true)
            .unwrap()
            .is_none()
    );
    assert_eq!(consumed.get(), 4);
    assert_eq!(walk.seen.len(), 2);
    assert_eq!(walk.edges_left, 0);
}

#[test]
fn i15_r2_focus_probes_stream_and_respect_graph_selection() {
    let store = Store::in_memory(StoreOptions::default());
    store
        .load(&[Source::from_bytes(
            b"@prefix ex: <http://ex.org/> .
                ex:hub ex:p ex:a, ex:b ; ex:q ex:hub .
                ex:a ex:r ex:hub . ex:b ex:r ex:hub .
                ex:excluded { ex:hub ex:p ex:hidden . ex:hidden ex:r ex:hub . }"
                .to_vec(),
            RdfFormat::TriG,
            None,
        )])
        .unwrap();
    let snap = store.snapshot();
    let data = DataGraph::new(snap.clone(), None, &[], &[]).unwrap();
    let hub = id(&snap, "hub");
    let hidden = id(&snap, "hidden");
    let exact = id(&snap, "b");
    for (predicate, forward) in [(id(&snap, "p"), true), (id(&snap, "r"), false)] {
        let mut walk = Walk::new(1, 1, &|| Ok(()));
        assert_eq!(
            walk.focus(&data, hub, predicate, Some(exact), forward)
                .unwrap(),
            Some(true)
        );
        assert_eq!(walk.edges_left, 0);
        let mut walk = Walk::new(1, 1, &|| Ok(()));
        assert_eq!(
            walk.focus(&data, hub, predicate, Some(hidden), forward)
                .unwrap(),
            Some(false)
        );
        assert_eq!(walk.edges_left, 0);
        let mut walk = Walk::new(1, 0, &|| Ok(()));
        assert_eq!(
            walk.focus(&data, hub, predicate, Some(hidden), forward)
                .unwrap(),
            None
        );

        let union = DataGraph::new(
            snap.clone(),
            Some(sparkles_core::sparql::ctx::UNION_GRAPH_IRI),
            &[],
            &[],
        )
        .unwrap();
        let mut walk = Walk::new(1, 1, &|| Ok(()));
        assert_eq!(
            walk.focus(&union, hub, predicate, None, forward).unwrap(),
            Some(true)
        );
        assert_eq!(walk.edges_left, 0);

        let check = || Err(Error::Cancelled);
        let mut walk = Walk::new(1, 1, &check);
        assert!(matches!(
            walk.focus(&data, hub, predicate, Some(hidden), forward),
            Err(Error::Cancelled)
        ));
    }
}

#[test]
fn cancellation_stops_skipped_selectors_and_empty_reverse_probes() {
    use std::cell::Cell;
    let (_, snap, plan) = fixture("ex:a ex:p ex:hub .");
    let graph = DataGraph::new(snap.clone(), None, &[], &[]).unwrap();
    let hub = id(&snap, "hub");
    let polls = Cell::new(0);
    let check = || {
        polls.set(polls.get() + 1);
        if polls.get() == 16 {
            Err(Error::Cancelled)
        } else {
            Ok(())
        }
    };
    let mut r = plan.resolve(&snap, &|| Ok(())).unwrap();
    r.steps = vec![(id(&snap, "p"), Dir::In); 500];
    let mut walk = Walk::new(10, 1, &check);
    assert!(matches!(
        walk.expand(&r, [Some(&graph), None], vec![hub], |_| {}),
        Err(Error::Cancelled)
    ));
    assert_eq!(walk.edges_left, 1);
    polls.set(0);
    let a = Association {
        node: NodeSelector::Term(snap.term(id(&snap, "a")).unwrap()),
        shape: crate::ShapeLabel::Start,
    };
    let map = ShapeMap(vec![a; 500]);
    let output = crate::shapemap::output_root(&snap, &Default::default(), None).unwrap();
    assert!(matches!(
        associations(
            &map,
            &snap,
            Some(&graph),
            [(hub, &snap.term(hub).unwrap())],
            &mut walk,
            output.budget()
        ),
        Err(Error::Cancelled)
    ));
}

#[test]
fn duplicate_selectors_share_pair_admission_and_refusal_is_explicit() {
    let (_, snap, _) = fixture("ex:a ex:p ex:hub .");
    let hub = id(&snap, "hub");
    let term = snap.term(hub).unwrap();
    let a = Association {
        node: NodeSelector::Term(term.clone()),
        shape: crate::ShapeLabel::Start,
    };
    let mut map = ShapeMap(vec![a.clone(); 100]);
    let nodes = [(hub, &term)];
    let output = crate::shapemap::output_root(&snap, &Default::default(), None).unwrap();
    let mut walk = Walk::new(1, 0, &|| Ok(()));
    walk.pairs_left = 1;
    assert_eq!(
        associations(&map, &snap, None, nodes, &mut walk, output.budget())
            .unwrap()
            .unwrap()
            .map
            .0
            .len(),
        1
    );
    assert_eq!(walk.pairs_left, 0);
    map.0.push(Association {
        shape: crate::ShapeLabel::Iri("urn:other".into()),
        ..a
    });
    walk.pairs_left = 1;
    assert!(
        associations(&map, &snap, None, nodes, &mut walk, output.budget())
            .unwrap()
            .is_none()
    );
}

#[test]
fn missing_stored_ids_are_errors_not_missing_matches() {
    let (_, snap, _) = fixture("ex:a ex:p ex:hub .");
    let graph = DataGraph::new(snap.clone(), None, &[], &[]).unwrap();
    let nc = crate::nc::NcPlan::new(
        &snap,
        &[crate::ir::NcIr {
            nc: crate::ast::NodeConstraint {
                min_length: Some(1),
                ..Default::default()
            },
            regex: None,
        }],
    );
    // Even a constraint with no facets must validate the id.
    let any = crate::nc::NcPlan::new(
        &snap,
        &[crate::ir::NcIr {
            nc: Default::default(),
            regex: None,
        }],
    );
    let output = crate::shapemap::output_root(&snap, &Default::default(), None).unwrap();
    for bad in [
        Id::delta(99999),
        Id::new(sparkles_core::id::Tag::Vocab, 99999),
    ] {
        let mut walk = Walk::new(1, 0, &|| Ok(()));
        assert!(
            Region::new(&output)
                .join(&ShapeMap(vec![]), &snap, &graph, [bad], &mut walk)
                .is_err()
        );
        assert!(any.check(crate::ir::NcId(0), bad).is_err());
        assert!(nc.check(crate::ir::NcId(0), bad).is_err());
        assert!(nc.explain(crate::ir::NcId(0), bad).is_err());
    }
}

#[test]
fn dependency_fix_region_holds_credit_until_drop_and_releases_on_refusal() {
    let large = "x".repeat(192 * 1024);
    let (_, snap, _) = fixture(&format!("ex:a ex:p ex:hub, \"{large}\" ."));
    let graph = DataGraph::new(snap.clone(), None, &[], &[]).unwrap();
    let pool = sparkles_core::sparql::pool::QueryPool::new(1024 * 1024);
    let opts = QueryOptions {
        pool: Some(pool.clone()),
        max_memory_bytes: Some(128 * 1024),
        ..Default::default()
    };
    let output = SnapshotOutputRoot::new(snap.clone(), &opts).unwrap();
    let budget = output.budget();
    let hub = id(&snap, "hub");
    // Warm the decoder's query-wide account before comparing live credit.
    drop(output.term(hub).unwrap().unwrap());
    let before = super::super::tests::available_kib(budget);
    assert!(before > 16);
    assert!(pool.granted() > 0);
    let big_id = snap
        .lookup_term(&oxrdf::Literal::new_simple_literal(&large).into())
        .unwrap();
    let mut walk = Walk::new(10, 10, &|| Ok(()));
    let mut region = Region::new(&output);
    assert!(matches!(
        region.join(&ShapeMap::default(), &snap, &graph, [big_id], &mut walk),
        Err(Error::BudgetExceeded(b)) if b.kind == sparkles_core::error::BudgetKind::Memory
    ));
    assert_eq!(region.nodes().count(), 0);
    assert_eq!(super::super::tests::available_kib(budget), before);
    let association = |label: String| Association {
        node: NodeSelector::Term(snap.term(hub).unwrap()),
        shape: crate::ShapeLabel::Iri(label),
    };
    let map = ShapeMap(vec![association("l".repeat(8192)), association(large)]);
    assert!(region.join(&map, &snap, &graph, [hub], &mut walk).unwrap());
    let joined = super::super::tests::available_kib(budget);
    assert!(matches!(region.map(&map, &walk),
        Err(Error::BudgetExceeded(b)) if b.kind == sparkles_core::error::BudgetKind::Memory));
    assert_eq!(super::super::tests::available_kib(budget), joined);
    let mut small = Region::new(&output);
    let map = ShapeMap(vec![association("s".repeat(8192))]);
    assert!(small.join(&map, &snap, &graph, [hub], &mut walk).unwrap());
    let copied = small.map(&map, &walk).unwrap();
    assert!(super::super::tests::available_kib(budget) + 8 <= joined);
    drop(copied);
    drop(small);
    drop(region);
    assert_eq!(super::super::tests::available_kib(budget), before);
    drop(output);
    assert_eq!(pool.granted(), 0);
}

#[test]
fn reused_selector_index_drops_incident_hits_between_graphs() {
    let (_, snap, _) = fixture("ex:a ex:p ex:hub .");
    let graph = DataGraph::new(snap.clone(), None, &[], &[]).unwrap();
    let a = id(&snap, "a");
    let term = snap.term(a).unwrap();
    let map = ShapeMap(vec![
        Association {
            node: NodeSelector::Focus {
                subject: None,
                predicate: oxrdf::NamedNode::new_unchecked("http://ex.org/p"),
                object: None,
                focus_is_subject: true,
            },
            shape: crate::ShapeLabel::Start,
        };
        17
    ]);
    let output = crate::shapemap::output_root(&snap, &Default::default(), None).unwrap();
    let mut index = None;
    for (data, expected) in [(Some(&graph), 1), (None, 0), (Some(&graph), 1)] {
        let mut walk = Walk::new(10, 100, &|| Ok(()));
        let found = indexed_associations(
            &map,
            &snap,
            data,
            [(a, &term)],
            &mut walk,
            output.budget(),
            &mut index,
        )
        .unwrap()
        .unwrap();
        assert_eq!(found.map.0.len(), expected);
    }
}
