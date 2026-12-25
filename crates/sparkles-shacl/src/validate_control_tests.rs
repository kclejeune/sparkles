use super::*;
use sparkles_core::io::{RdfFormat, Source};
use sparkles_core::store::{Store, StoreOptions};

thread_local! {
    static EXPIRE_IN_CONFORMANCE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

pub(super) fn conformance_probe_armed() -> bool {
    EXPIRE_IN_CONFORMANCE.get()
}

pub(super) fn observe_conformance_probe() {
    if EXPIRE_IN_CONFORMANCE.replace(false) {
        crate::data::set_deadline_checks_left(Some(16));
    }
}

#[test]
fn conformance_target_probes_poll_excluded_and_deleted_adjacency() {
    use crate::vocab::{SH_NS, SHNEX_NS};
    use sparkles_core::index::Perm;
    use std::fmt::Write;

    let store = Store::in_memory(StoreOptions {
        bulk_threshold: 1,
        ..Default::default()
    });
    let mut input = String::from("<urn:x> <urn:keep> <urn:o> .\n<urn:x> <urn:bad> <urn:o> .\n");
    for i in 0..4096 {
        writeln!(input, "<urn:x> <urn:hidden> <urn:o:{i}> <urn:excluded> .").unwrap();
    }
    store
        .load(&[Source::from_bytes(
            input.into_bytes(),
            RdfFormat::NQuads,
            None,
        )])
        .unwrap();
    let before = store.snapshot();
    let excluded = before.lookup_iri("urn:excluded").unwrap();
    let mut tx = store.write();
    for key in before.scan_keys(Perm::Gspo, &[excluded.0]).unwrap() {
        assert!(tx.delete(Perm::Gspo.to_quad(&key)).unwrap());
    }
    tx.commit().unwrap();
    let after = store.snapshot();
    assert_eq!(after.delta.deletes(), 4096);
    let opts = ValidateOptions {
        data_graph: Some(sparkles_core::sparql::ctx::UNION_GRAPH_IRI.into()),
        exclude_graphs: vec!["urn:excluded".into()],
        deadline: Instant::now().checked_add(Duration::from_secs(60)),
        parallel: false,
        ..Default::default()
    };
    let mut misses = Vec::new();
    for (target, expected_len) in [
        ("sh:targetWhere <urn:probe>", 0),
        ("sh:targetNode [ shnex:nodesMatching <urn:probe> ]", 0),
        (
            "sh:targetNode [ shnex:conformsToShape ( <urn:x> <urn:probe> ) ]",
            1,
        ),
    ] {
        let shapes = Shapes::parse_for_gate(
            &format!(
                "@prefix sh: <{SH_NS}> . @prefix shnex: <{SHNEX_NS}> .
                 <urn:S> {target} .
                 <urn:probe> sh:hasValue <urn:x> ; sh:closed true ;
                     sh:ignoredProperties ( <urn:keep> ) ."
            ),
            RdfFormat::Turtle,
            None,
            None,
        )
        .unwrap();
        let si = shapes.by_node[&Term::from(NamedNode::new_unchecked("urn:S"))];
        for snap in [&before, &after] {
            let (data, ids) = DataGraph::new(
                snap.clone(),
                opts.data_graph.as_deref(),
                &opts.extra_graphs,
                &opts.exclude_graphs,
                &shapes,
            )
            .unwrap();
            let engine = Engine::new(&shapes, &data, ids, &opts).unwrap();
            assert_eq!(engine.focus_nodes(si).unwrap().len(), expected_len);
            let _clock = crate::data::ScopedDeadlineChecks::expire_after(100);
            EXPIRE_IN_CONFORMANCE.set(true);
            let result = engine.focus_nodes(si);
            assert!(
                !EXPIRE_IN_CONFORMANCE.replace(false),
                "{target} never entered conforms"
            );
            if !matches!(
                result.as_ref().err().and_then(|e| e.downcast_ref()),
                Some(sparkles_core::Error::Timeout)
            ) {
                misses.push(format!(
                    "{target} with {} tombstones missed timeout: {result:?}",
                    snap.delta.deletes()
                ));
            }
        }
    }
    assert!(misses.is_empty(), "{}", misses.join("\n"));
}

#[test]
fn controlled_target_probes_check_class_comparison_and_list_reads() {
    use crate::vocab::{SH_NS, SHNEX_NS, rdf};
    use std::fmt::Write;

    for (constraint, predicate) in [
        ("sh:class <urn:MissingClass>", rdf::TYPE.as_str()),
        ("sh:equals <urn:compared>", "urn:compared"),
        ("sh:minListLength 1", rdf::FIRST.as_str()),
    ] {
        let store = Store::in_memory(StoreOptions {
            bulk_threshold: 1,
            ..Default::default()
        });
        let mut input = String::from("<urn:x> <urn:keep> <urn:o> .\n");
        for i in 0..4096 {
            writeln!(input, "<urn:x> <{predicate}> <urn:o:{i}> <urn:hidden> .").unwrap();
        }
        store
            .load(&[Source::from_bytes(
                input.into_bytes(),
                RdfFormat::NQuads,
                None,
            )])
            .unwrap();
        let snap = store.snapshot();
        let shapes = Shapes::parse_for_gate(
            &format!(
                "@prefix sh: <{SH_NS}> . @prefix shnex: <{SHNEX_NS}> .
                 <urn:S> sh:targetNode [
                     shnex:conformsToShape ( <urn:x> <urn:probe> )
                 ] .
                 <urn:probe> {constraint} ."
            ),
            RdfFormat::Turtle,
            None,
            None,
        )
        .unwrap();
        let si = shapes.by_node[&Term::from(NamedNode::new_unchecked("urn:S"))];
        let opts = ValidateOptions {
            data_graph: Some(sparkles_core::sparql::ctx::UNION_GRAPH_IRI.into()),
            exclude_graphs: vec!["urn:hidden".into()],
            deadline: Instant::now().checked_add(Duration::from_secs(60)),
            ..Default::default()
        };
        let (data, ids) = DataGraph::new(
            snap,
            opts.data_graph.as_deref(),
            &[],
            &opts.exclude_graphs,
            &shapes,
        )
        .unwrap();
        let engine = Engine::new(&shapes, &data, ids, &opts).unwrap();
        let false_node = engine.lit_id(&Literal::from(false).into());
        assert_eq!(
            engine.focus_nodes(si).unwrap(),
            [false_node],
            "{constraint}"
        );
        let _clock = crate::data::ScopedDeadlineChecks::expire_after(100);
        EXPIRE_IN_CONFORMANCE.set(true);
        let result = engine.focus_nodes(si);
        assert!(!EXPIRE_IN_CONFORMANCE.replace(false), "{constraint}");
        assert!(
            matches!(
                result.as_ref().err().and_then(|e| e.downcast_ref()),
                Some(sparkles_core::Error::Timeout)
            ),
            "{constraint}: {result:?}"
        );
    }
}

#[test]
fn checked_graph_plans_keep_public_shacl_graph_answers() {
    use sparkles_core::sparql::QueryOptions;

    let store = Store::in_memory(StoreOptions::default());
    store
        .load(&[Source::from_bytes(
            b"<urn:x> <urn:p> 1 .
          <urn:x> { <urn:x> <urn:p> 2 . }
          <urn:excluded> { <urn:x> <urn:p> 3 . }
          _:named { <urn:x> <urn:q> 4 . }"
                .to_vec(),
            RdfFormat::TriG,
            None,
        )])
        .unwrap();
    let snap = store.snapshot();
    let opts = ValidateOptions {
        exclude_graphs: vec!["urn:excluded".into()],
        parallel: false,
        ..Default::default()
    };
    for (query, expected) in [
        ("SELECT $this ?value { GRAPH ?value {} }", 3),
        (
            "SELECT $this ?value { GRAPH ?value { OPTIONAL { $this <urn:p> ?o } FILTER (!BOUND(?value)) } }",
            3,
        ),
        (
            "SELECT $this ?value { GRAPH $this { $this <urn:p> ?value } }",
            1,
        ),
        (
            "SELECT $this ?value { GRAPH <urn:excluded> { $this <urn:p> ?value } }",
            1,
        ),
        (
            "SELECT $this ?value { GRAPH <urn:x-arq:DefaultGraph> { $this <urn:p> ?value } }",
            1,
        ),
        (
            "SELECT $this ?value { GRAPH <urn:x-arq:UnionGraph> { $this <urn:p> ?value } }",
            2,
        ),
    ] {
        let shape = format!(
            "@prefix sh: <http://www.w3.org/ns/shacl#> .
             <urn:S> sh:targetNode <urn:x> ; sh:sparql [ sh:select '{query}' ] ."
        );
        let shapes = Shapes::parse(&shape, RdfFormat::Turtle, None).unwrap();
        let ordinary = validate(&snap, &shapes, &opts).unwrap();
        assert_eq!(ordinary.results.len(), expected, "{query}");
        let checked =
            validate_controlled(&snap, &shapes, &opts, &QueryOptions::default(), None).unwrap();
        assert_eq!(checked, ordinary, "{query}");
        assert!(
            Shapes::parse_for_gate(&shape, RdfFormat::Turtle, None, None).is_err(),
            "{query}"
        );
    }
}

#[test]
fn validation_setup_uses_the_earlier_deadline_and_preserves_absolute_on_overflow() {
    let now = Instant::now();
    let absolute = now + Duration::from_secs(120);
    let mut opts = ValidateOptions {
        deadline: Some(absolute),
        timeout: Some(Duration::from_secs(60)),
        ..Default::default()
    };
    let deadline = ValidationControls::new(&opts).deadline.unwrap();
    assert!(deadline >= now + Duration::from_secs(60) && deadline < absolute);
    opts.deadline = Some(now);
    assert_eq!(ValidationControls::new(&opts).deadline, Some(now));
    opts.timeout = Some(Duration::MAX);
    assert_eq!(ValidationControls::new(&opts).deadline, Some(now));
}

#[test]
fn controlled_public_named_graph_planning_obeys_memory_cap() {
    use sparkles_core::error::{Budget, BudgetKind};
    use sparkles_core::sparql::{QueryOptions, ctx::DEFAULT_GRAPH_IRI};
    use std::fmt::Write;
    use std::sync::atomic::AtomicU64;

    let store = Store::in_memory(StoreOptions::default());
    let mut data = String::from("<urn:focus> <urn:p> <urn:o> .\n");
    for i in 0..4096 {
        writeln!(data, "<urn:focus> <urn:p> <urn:o> <urn:g:{i}> .").unwrap();
    }
    store
        .load(&[Source::from_bytes(
            data.into_bytes(),
            RdfFormat::NQuads,
            None,
        )])
        .unwrap();
    let snap = store.snapshot();
    let opts = ValidateOptions {
        data_graph: Some(DEFAULT_GRAPH_IRI.into()),
        parallel: false,
        ..Default::default()
    };
    let max_memory_bytes = Some(24 * 1024);
    let baseline = Shapes::parse(
        "@prefix sh: <http://www.w3.org/ns/shacl#> .
         <urn:S> sh:targetNode <urn:focus> ;
             sh:sparql [ sh:select 'SELECT $this WHERE {} LIMIT 1' ] .",
        RdfFormat::Turtle,
        None,
    )
    .unwrap();
    let baseline_query = QueryOptions {
        max_memory_bytes,
        ..Default::default()
    };
    let control = validate_controlled(&snap, &baseline, &opts, &baseline_query, None).unwrap();
    assert_eq!(
        control.results.len(),
        1,
        "the tight cap must admit checked setup"
    );
    let mut misses = Vec::new();
    for group in ["", "OPTIONAL { <urn:focus> <urn:p> ?o }"] {
        let shapes = Shapes::parse(
            &format!(
                "@prefix sh: <http://www.w3.org/ns/shacl#> .
                 <urn:S> sh:targetNode <urn:focus> ;
                     sh:sparql [ sh:select 'SELECT $this WHERE {{ GRAPH ?g {{ {group} }} }} LIMIT 1' ] ."
            ),
            RdfFormat::Turtle,
            None,
        )
        .unwrap();
        let generous = QueryOptions {
            max_memory_bytes: Some(64 << 20),
            ..Default::default()
        };
        let result = validate_controlled(&snap, &shapes, &opts, &generous, None).unwrap();
        assert_eq!(result.results.len(), 1, "{group}");
        let work = Arc::new(AtomicU64::new(0));
        let tight = QueryOptions {
            max_memory_bytes,
            max_rows_produced: Some(1 << 20),
            work: Some(work.clone()),
            ..Default::default()
        };
        crate::sparql::take_embedded_plans();
        let result = validate_controlled(&snap, &shapes, &opts, &tight, None);
        let planned = crate::sparql::take_embedded_plans();
        let produced = work.load(AtomicOrdering::Relaxed);
        if !matches!(
            result.as_ref().err().and_then(|e| e.downcast_ref()),
            Some(sparkles_core::Error::BudgetExceeded(Budget {
                kind: BudgetKind::Memory,
                ..
            }))
        ) || produced != 0
            || planned != 0
        {
            misses.push(format!(
                "GRAPH {{ {group} }} did not refuse during preparation: {result:?}, produced {produced}, completed plans {planned}"
            ));
        }
    }
    assert!(misses.is_empty(), "{}", misses.join("\n"));
}

#[test]
fn controlled_public_graph_r12_refuses_wide_exists_during_preparation() {
    use sparkles_core::error::{Budget, BudgetKind};
    use sparkles_core::sparql::QueryOptions;
    use std::sync::atomic::AtomicU64;

    let store = Store::in_memory(StoreOptions::default());
    store
        .load(&[Source::from_bytes(
            b"<urn:focus> <urn:p> <urn:o> .
              <urn:g:0> { <urn:focus> <urn:p> <urn:o> . }
              <urn:g:1> { <urn:focus> <urn:p> <urn:o> . }"
                .to_vec(),
            RdfFormat::TriG,
            None,
        )])
        .unwrap();
    let expr = format!(
        "<urn:missing> <urn:p> \"{}\" . <urn:missing> <urn:q> \"{}\" .",
        "L".repeat(65_521),
        "M".repeat(65_519),
    );
    let shape = format!(
        "@prefix sh: <http://www.w3.org/ns/shacl#> .
         <urn:S> sh:targetNode <urn:focus> ;
         sh:sparql [ sh:select '''SELECT $this WHERE {{
           GRAPH ?g {{ BIND(EXISTS {{ {expr} }} AS ?hit) }}
         }} LIMIT 1''' ] ."
    );
    let snap = store.snapshot();
    let shapes = Shapes::parse(&shape, RdfFormat::Turtle, None).unwrap();
    let opts = ValidateOptions {
        parallel: false,
        ..Default::default()
    };
    let ordinary = validate(&snap, &shapes, &opts).unwrap();
    assert_eq!(ordinary.results.len(), 1);
    let generous = QueryOptions {
        max_memory_bytes: Some(8 << 20),
        ..Default::default()
    };
    let checked = validate_controlled(&snap, &shapes, &opts, &generous, None).unwrap();
    assert_eq!(checked, ordinary);
    let rows = Arc::new(AtomicU64::new(0));
    let tight = QueryOptions {
        max_memory_bytes: Some(24 * 1024),
        max_rows_produced: Some(1 << 20),
        work: Some(rows.clone()),
        ..Default::default()
    };
    crate::sparql::take_embedded_plans();
    let result = validate_controlled(&snap, &shapes, &opts, &tight, None);
    let planned = crate::sparql::take_embedded_plans();
    let produced = rows.load(AtomicOrdering::Relaxed);
    assert!(
        matches!(
            result.as_ref().err().and_then(|error| error.downcast_ref()),
            Some(sparkles_core::Error::BudgetExceeded(Budget {
                kind: BudgetKind::Memory,
                ..
            }))
        ) && planned == 0
            && produced == 0,
        "wide GRAPH syntax reached execution: {result:?}, completed plans {planned}, produced {produced}"
    );
}

#[test]
fn controlled_public_setup_observes_cancellation_and_relative_timeout() {
    use sparkles_core::sparql::QueryOptions;
    use std::fmt::Write;

    let store = Store::in_memory(StoreOptions::default());
    let snap = store.snapshot();
    let mut input = String::from("@prefix sh: <http://www.w3.org/ns/shacl#> .\n");
    for i in 0..1024 {
        writeln!(input, "<urn:S> sh:targetNode <urn:target:{i}> .").unwrap();
    }
    let shapes = Shapes::parse(&input, RdfFormat::Turtle, None).unwrap();
    assert!(shapes.terms.len() >= 1024);
    let mut misses = Vec::new();
    for source in ["legacy", "linked", "relative"] {
        let flag = Arc::new(AtomicBool::new(source == "legacy"));
        let opts = ValidateOptions {
            cancel: (source == "legacy").then(|| flag.clone()),
            cancellation: (source == "linked")
                .then(|| sparkles_core::task::Cancellation::from_flags([flag.clone()])),
            timeout: (source == "relative").then_some(Duration::ZERO),
            parallel: false,
            ..Default::default()
        };
        crate::data::observe_mapping_with((source == "linked").then(|| flag.clone()));
        let result = validate_controlled(&snap, &shapes, &opts, &QueryOptions::default(), None);
        let visited = crate::data::mapped_terms();
        crate::data::observe_mapping_with(None);
        let typed = result.as_ref().err().and_then(|e| e.downcast_ref());
        let passed = match source {
            "relative" => matches!(typed, Some(sparkles_core::Error::Timeout)) && visited == 0,
            "legacy" => matches!(typed, Some(sparkles_core::Error::Cancelled)) && visited == 0,
            _ => {
                matches!(typed, Some(sparkles_core::Error::Cancelled))
                    && (5..=256).contains(&visited)
            }
        };
        if !passed {
            misses.push(format!("{source} mapped {visited} terms: {result:?}"));
        }
    }
    assert!(misses.is_empty(), "{}", misses.join("\n"));
}

#[test]
fn embedded_queries_keep_physical_default_and_named_graph_access() {
    use sparkles_core::sparql::ctx::DEFAULT_GRAPH_IRI;
    let store = Store::in_memory(StoreOptions {
        union_default_graph: true,
        ..Default::default()
    });
    store
        .load(&[Source::from_bytes(
            br#"@prefix sh: <http://www.w3.org/ns/shacl#> .
                <urn:x> <urn:p> "default" .
                _:g { <urn:x> <urn:p> "blank", "default" . }
                <urn:extra> { <urn:x> <urn:p> "extra" . }
                <urn:shapes> {
                    <urn:x> <urn:p> "shapes" .
                    <urn:S> sh:targetNode <urn:x> ;
                        sh:sparql [
                            sh:select '''SELECT $this ?value {
                                $this <urn:p> ?value .
                                GRAPH $shapesGraph { $this <urn:p> "shapes" }
                            }'''
                        ] .
                }"#
            .to_vec(),
            RdfFormat::TriG,
            None,
        )])
        .unwrap();
    let snap = store.snapshot();
    let shapes = Shapes::from_store(&snap, Some("urn:shapes")).unwrap();
    let queries = sparkles_core::sparql::QueryOptions {
        max_memory_bytes: Some(1 << 20),
        ..Default::default()
    };
    for (selection, extra, exclude, expected) in [
        (
            None,
            vec![],
            vec!["urn:shapes"],
            vec!["blank", "default", "extra"],
        ),
        (Some("urn:extra"), vec![], vec![], vec!["extra"]),
        (
            Some(DEFAULT_GRAPH_IRI),
            vec!["urn:extra"],
            vec![],
            vec!["default", "extra"],
        ),
        (
            Some(DEFAULT_GRAPH_IRI),
            vec![],
            vec![DEFAULT_GRAPH_IRI],
            vec![],
        ),
    ] {
        let opts = ValidateOptions {
            data_graph: selection.map(str::to_owned),
            extra_graphs: extra.into_iter().map(str::to_owned).collect(),
            exclude_graphs: exclude.into_iter().map(str::to_owned).collect(),
            ..Default::default()
        };
        let mut values = validate_controlled(&snap, &shapes, &opts, &queries, None)
            .unwrap()
            .results
            .into_iter()
            .map(|r| match r.value.unwrap() {
                Term::Literal(literal) => literal.value().to_owned(),
                term => panic!("expected a literal result, got {term}"),
            })
            .collect::<Vec<_>>();
        values.sort();
        assert_eq!(values, expected, "{selection:?}");
    }
}

#[test]
fn target_scan_expires_inside_excluded_or_deleted_rows() {
    let (_store, before, after, _) = crate::data::scan_fixture();
    for target in ["targetSubjectsOf", "targetObjectsOf"] {
        let shapes = Shapes::parse(
            &format!("<urn:S> <http://www.w3.org/ns/shacl#{target}> <urn:p> ."),
            RdfFormat::Turtle,
            None,
        )
        .unwrap();
        for snap in [&before, &after] {
            let deadline = Instant::now().checked_add(Duration::from_secs(60));
            let opts = ValidateOptions {
                data_graph: Some(sparkles_core::sparql::ctx::UNION_GRAPH_IRI.into()),
                exclude_graphs: vec!["urn:shapes".into()],
                deadline,
                parallel: false,
                ..Default::default()
            };
            let (data, ids) = DataGraph::new(
                snap.clone(),
                opts.data_graph.as_deref(),
                &opts.extra_graphs,
                &opts.exclude_graphs,
                &shapes,
            )
            .unwrap();
            let engine = Engine::new(&shapes, &data, ids, &opts).unwrap();
            assert!(engine.focus_nodes(0).unwrap().is_empty());
            let _clock = crate::data::ScopedDeadlineChecks::expire_after(8);
            let result = engine.focus_nodes(0);
            assert!(
                matches!(
                    result.as_ref().err().and_then(|e| e.downcast_ref()),
                    Some(sparkles_core::Error::Timeout)
                ),
                "{target} finished without a raw-scan timeout: {result:?}"
            );
        }
    }
}

#[test]
fn target_expression_expires_inside_excluded_and_deleted_rows() {
    use crate::vocab::{SH_NS, SHNEX_NS, rdf};
    use sparkles_core::index::Perm;
    use std::fmt::Write;

    let store = Store::in_memory(StoreOptions {
        bulk_threshold: 1,
        ..Default::default()
    });
    let mut input = String::new();
    for i in 0..4096 {
        writeln!(
            input,
            "<urn:fixed> <urn:p> <urn:o:{i}> <urn:excluded> .
             <urn:s:{i}> {} <urn:Class> <urn:excluded> .",
            rdf::TYPE
        )
        .unwrap();
    }
    store
        .load(&[Source::from_bytes(
            input.into_bytes(),
            RdfFormat::NQuads,
            None,
        )])
        .unwrap();
    let before = store.snapshot();
    assert_eq!(before.delta.inserts(), 0);
    let graph = before.lookup_iri("urn:excluded").unwrap();
    let mut tx = store.write();
    for key in before.scan_keys(Perm::Gspo, &[graph.0]).unwrap() {
        assert!(tx.delete(Perm::Gspo.to_quad(&key)).unwrap());
    }
    tx.commit().unwrap();
    let after = store.snapshot();
    assert_eq!(after.delta.deletes(), 8192);
    let mut misses = Vec::new();
    for expression in [
        "shnex:pathValues <urn:p> ; shnex:focusNode <urn:fixed>",
        "shnex:instancesOf <urn:Class>",
    ] {
        let shapes = Shapes::parse_for_gate(
            &format!(
                "@prefix sh: <{SH_NS}> .
                 @prefix shnex: <{SHNEX_NS}> .
                 <urn:S> sh:targetNode [ {expression} ] ."
            ),
            RdfFormat::Turtle,
            None,
            None,
        )
        .unwrap();
        assert!(matches!(
            shapes.shapes[0].targets.as_slice(),
            [Target::Expr(_)]
        ));
        let opts = ValidateOptions {
            data_graph: Some(sparkles_core::sparql::ctx::UNION_GRAPH_IRI.into()),
            exclude_graphs: vec!["urn:excluded".into()],
            deadline: Instant::now().checked_add(Duration::from_secs(60)),
            parallel: false,
            ..Default::default()
        };
        for snap in [&before, &after] {
            let (data, ids) = DataGraph::new(
                snap.clone(),
                opts.data_graph.as_deref(),
                &opts.extra_graphs,
                &opts.exclude_graphs,
                &shapes,
            )
            .unwrap();
            let engine = Engine::new(&shapes, &data, ids, &opts).unwrap();
            assert!(engine.focus_nodes(0).unwrap().is_empty());
            let _clock = crate::data::ScopedDeadlineChecks::expire_after(16);
            let result = engine.focus_nodes(0);
            if !matches!(
                result.as_ref().err().and_then(|e| e.downcast_ref()),
                Some(sparkles_core::Error::Timeout)
            ) {
                misses.push(format!(
                    "{expression} with {} tombstones finished without a raw-scan timeout: {result:?}",
                    snap.delta.deletes()
                ));
            }
        }
    }
    assert!(misses.is_empty(), "{}", misses.join("\n"));
}

#[test]
fn engine_setup_checks_inside_wide_path_translation() {
    use crate::vocab::SH_NS;
    let list = vec!["<urn:p>"; 1024].join(" ");
    let shapes = Shapes::parse_for_gate(
        &format!(
            "@prefix sh: <{SH_NS}> .
             <urn:S> sh:targetNode <urn:x> ; sh:path ({list}) ."
        ),
        RdfFormat::Turtle,
        None,
        None,
    )
    .unwrap();
    let store = Store::in_memory(StoreOptions::default());
    let (data, ids) = DataGraph::new(store.snapshot(), None, &[], &[], &shapes).unwrap();
    let deadline = Instant::now().checked_add(Duration::from_secs(60));
    let opts = ValidateOptions {
        deadline,
        ..Default::default()
    };
    let engine = Engine::new(&shapes, &data, ids.clone(), &opts).unwrap();
    assert!(matches!(engine.paths[0].as_ref(), Some(CPath::Seq(paths)) if paths.len() == 1024));
    let observed = crate::path::ObservePathCompile::start();
    let result = Engine::new(&shapes, &data, ids, &opts);
    let visited = observed.count();
    assert!(
        matches!(
            result.as_ref().err().and_then(|e| e.downcast_ref()),
            Some(sparkles_core::Error::Timeout)
        ),
        "wide path setup finished after translating {visited} predicates"
    );
    assert!(
        (5..=6).contains(&visited),
        "translated {visited} predicates"
    );
}

#[test]
fn controlled_setup_cancels_during_physical_path_translation() {
    use crate::path::ObservePathCompile;
    use crate::vocab::SH_NS;
    use sparkles_core::sparql::QueryOptions;

    let list = vec!["<urn:p>"; 1024].join(" ");
    let shapes = Shapes::parse(
        &format!(
            "@prefix sh: <{SH_NS}> .
             <urn:S> sh:targetNode <urn:x> ; sh:path ({list}) ."
        ),
        RdfFormat::Turtle,
        None,
    )
    .unwrap();
    let store = Store::in_memory(StoreOptions::default());
    let flag = Arc::new(AtomicBool::new(false));
    let opts = ValidateOptions {
        cancellation: Some(sparkles_core::task::Cancellation::from_flags(
            [flag.clone()],
        )),
        ..Default::default()
    };
    let observed = ObservePathCompile::cancel_during_compile(flag);
    let result = validate_controlled(
        &store.snapshot(),
        &shapes,
        &opts,
        &QueryOptions::default(),
        None,
    );
    assert!(matches!(
        result.as_ref().err().and_then(|e| e.downcast_ref()),
        Some(sparkles_core::Error::Cancelled)
    ));
    assert_eq!(observed.count(), 5);
}

#[test]
fn operation_controls_reach_engine_and_sparql_context() {
    let store = Store::in_memory(StoreOptions::default());
    store
        .load(&[Source::from_bytes(
            b"<urn:focus> <urn:p> <urn:o> .".to_vec(),
            RdfFormat::Turtle,
            None,
        )])
        .unwrap();
    let snap = store.snapshot();
    let shapes = Shapes::parse("@prefix sh: <http://www.w3.org/ns/shacl#> . <urn:S> a sh:NodeShape ; sh:targetNode <urn:focus> ; sh:sparql [ sh:select 'SELECT $this WHERE {}' ] .", RdfFormat::Turtle, None).unwrap();
    let si = shapes
        .shapes
        .iter()
        .position(|s| s.node == Term::NamedNode(NamedNode::new_unchecked("urn:S")))
        .unwrap();
    let constraint = shapes.shapes[si]
        .constraints
        .iter()
        .find_map(|c| match c {
            Constraint::Sparql(c) => Some(c),
            _ => None,
        })
        .unwrap();
    for controlled in [false, true] {
        for source in 0..3 {
            let flag = Arc::new(AtomicBool::new(false));
            let primary = Arc::new(AtomicBool::new(false));
            let opts = ValidateOptions {
                cancel: Some(primary.clone()),
                cancellation: Some(sparkles_core::task::Cancellation::from_flags(
                    [flag.clone()],
                )),
                ..Default::default()
            };
            let (mut data, ids) = DataGraph::new(snap.clone(), None, &[], &[], &shapes).unwrap();
            let focus = data.resolve(
                &Term::NamedNode(NamedNode::new_unchecked("urn:focus")),
                false,
            );
            let mut engine = Engine::new(&shapes, &data, ids, &opts).unwrap();
            engine.query_limits = controlled.then(sparkles_core::sparql::QueryOptions::default);
            assert!(engine.check_limits().is_ok());
            match source {
                0 => flag.store(true, AtomicOrdering::Relaxed),
                1 => primary.store(true, AtomicOrdering::Relaxed),
                _ => engine.controls.deadline = Some(Instant::now()),
            }
            let native = engine.check_limits().unwrap_err();
            let query = engine
                .check_sparql(si, constraint, focus, &mut Out::collect())
                .unwrap_err();
            for error in [native, query] {
                let typed = error.downcast_ref::<sparkles_core::Error>();
                assert!(
                    if source < 2 {
                        matches!(typed, Some(sparkles_core::Error::Cancelled))
                    } else {
                        matches!(typed, Some(sparkles_core::Error::Timeout))
                    },
                    "{error}"
                );
            }
        }
    }
}

type DiscoveryPollHook = Option<Box<dyn FnMut(usize)>>;

thread_local! {
    static DISCOVERY_POLL_HOOK: std::cell::RefCell<DiscoveryPollHook> =
        const { std::cell::RefCell::new(None) };
}

pub(super) fn observe_discovery_poll(steps: usize) {
    DISCOVERY_POLL_HOOK.with(|h| {
        if let Some(f) = h.borrow_mut().as_mut() {
            f(steps);
        }
    });
}

struct DiscoveryHookGuard;
impl Drop for DiscoveryHookGuard {
    fn drop(&mut self) {
        DISCOVERY_POLL_HOOK.with(|h| *h.borrow_mut() = None);
    }
}

#[test]
fn discovery_polls_cancellation_inside_wide_constraint_list() {
    use std::fmt::Write;
    let store = Store::in_memory(StoreOptions::default());
    let snap = store.snapshot();

    // Wide single shape (2,048 constraints): cancel starts false so data-graph
    // preparation finishes cleanly, then trips at step 512 inside discovery.
    let mut wide_ttl = String::from(
        "@prefix sh: <http://www.w3.org/ns/shacl#> .\n\
         @prefix ex: <http://ex.org/> .\n\
         ex:Wide a sh:NodeShape ; sh:targetNode ex:x, ex:y ;\n",
    );
    for i in 0..2048 {
        writeln!(wide_ttl, "  sh:minLength {i} ;").unwrap();
    }
    wide_ttl.push_str(".\n");
    let wide_shapes = Shapes::parse(&wide_ttl, RdfFormat::Turtle, None).unwrap();

    let cancel = Arc::new(AtomicBool::new(false));
    let last_step = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let c_hook = Arc::clone(&cancel);
    let s_hook = Arc::clone(&last_step);
    let _guard = DiscoveryHookGuard;
    DISCOVERY_POLL_HOOK.with(|h| {
        *h.borrow_mut() = Some(Box::new(move |steps| {
            s_hook.store(steps, AtomicOrdering::Relaxed);
            if steps >= 512 {
                c_hook.store(true, AtomicOrdering::Relaxed);
            }
        }));
    });
    let err = validate(
        &snap,
        &wide_shapes,
        &ValidateOptions {
            parallel: false,
            cancel: Some(cancel),
            ..Default::default()
        },
    )
    .expect_err("cancellation triggered inside wide discovery must return Cancelled");
    assert!(
        matches!(
            err.downcast_ref::<sparkles_core::Error>(),
            Some(sparkles_core::Error::Cancelled)
        ),
        "expected Cancelled, got {err:#}"
    );
    assert_eq!(last_step.load(AtomicOrdering::Relaxed), 512);
    drop(_guard);
}

#[test]
fn discovery_expands_each_shared_child_once() {
    use std::fmt::Write;
    let store = Store::in_memory(StoreOptions::default());
    let snap = store.snapshot();

    // Shared-children chain DAG: 100 chain shapes each referencing the same 40 shared
    // children and the next chain shape (4,099 edges, 140 distinct shapes). Visitation on
    // push guarantees each shared child is only expanded once.
    let mut dag_ttl = String::from(
        "@prefix sh: <http://www.w3.org/ns/shacl#> .\n\
         @prefix ex: <http://ex.org/> .\n",
    );
    for s in 0..40 {
        writeln!(dag_ttl, "ex:Shared{s} a sh:NodeShape ; sh:minLength 0 .").unwrap();
    }
    for i in 0..100 {
        write!(dag_ttl, "ex:Chain{i} a sh:NodeShape ;").unwrap();
        if i == 0 {
            write!(dag_ttl, " sh:targetNode ex:x, ex:y ;").unwrap();
        }
        for s in 0..40 {
            write!(dag_ttl, " sh:property ex:Shared{s} ;").unwrap();
        }
        if i + 1 < 100 {
            writeln!(dag_ttl, " sh:property ex:Chain{} .", i + 1).unwrap();
        } else {
            writeln!(dag_ttl, " .").unwrap();
        }
    }
    let dag_shapes = Shapes::parse(&dag_ttl, RdfFormat::Turtle, None).unwrap();

    let max_step = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let s_hook = Arc::clone(&max_step);
    let _guard = DiscoveryHookGuard;
    DISCOVERY_POLL_HOOK.with(|h| {
        *h.borrow_mut() = Some(Box::new(move |steps| {
            s_hook.fetch_max(steps, AtomicOrdering::Relaxed);
        }));
    });
    let report = validate(
        &snap,
        &dag_shapes,
        &ValidateOptions {
            parallel: false,
            ..Default::default()
        },
    )
    .unwrap();
    assert!(report.conforms);

    // A step visits one edge or constraint, or leaves one shape, and every 256th is
    // observed. One expansion per shape takes under 4,300 steps, and expanding the shared
    // children again for each chain shape would take over 8,192.
    let steps = max_step.load(AtomicOrdering::Relaxed);
    assert!(
        (4096..8192).contains(&steps),
        "discovery of the shared-children DAG reached step {steps}"
    );
}
