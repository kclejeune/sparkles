//! A run resolves its input graphs within its memory limit and its cancellation, before
//! and under the writer lock.
use super::*;
use crate::alloc_probe::peak_and_largest_of;
use crate::budget::Budget;
use crate::inputs::{
    ImportMode, LocationMapping, MappingEntry, OWL_IMPORTS, UNCONTROLLED_IMPORT_SCANS, resolve,
    resolve_run,
};
use sparkles_core::io::{RdfFormat, Source};
use sparkles_core::store::{Store, StoreOptions};
use std::cell::Cell;
use std::fmt::Write;

const IMPORTS: usize = 20_000;

/// A store with one inference, and `IMPORTS` imports in the default graph or in `graph`.
fn store_with_imports(graph: Option<&str>) -> Store {
    store_with(IMPORTS, graph)
}

fn store_with(imports: usize, graph: Option<&str>) -> Store {
    let store = Store::in_memory(StoreOptions {
        // the deletions below stay a delta over the base
        bulk_threshold: 1_000_000,
        ..Default::default()
    });
    let mut text = String::from(
        "<urn:C> <http://www.w3.org/2000/01/rdf-schema#subClassOf> <urn:B> .\n\
         <urn:x> <http://www.w3.org/1999/02/22-rdf-syntax-ns#type> <urn:C> .\n",
    );
    let graph = graph.map_or(String::new(), |g| format!("<{g}> "));
    for i in 0..imports {
        writeln!(text, "<urn:o> <{OWL_IMPORTS}> <urn:missing:{i}> {graph}.").unwrap();
    }
    store
        .load(&[Source::from_bytes(
            text.into_bytes(),
            RdfFormat::NQuads,
            None,
        )])
        .unwrap();
    store
}

fn dry_run(max_memory: usize) -> ReasonOptions {
    ReasonOptions {
        dry_run: true,
        threads: Some(1),
        max_memory: Some(max_memory),
        ..Default::default()
    }
}

#[test]
fn a_resolution_reads_the_imports_of_other_graphs_in_place() {
    let store = store_with_imports(Some("urn:excluded"));
    let snap = store.snapshot();
    let inputs = Inputs::default();
    // a list of the scanned keys alone would take 640 kB
    let budget = Budget::new(Some(64 << 10));
    UNCONTROLLED_IMPORT_SCANS.set(0);
    let (resolved, held) = resolve_run(&snap, &inputs, &budget, &|| Ok(())).unwrap();
    assert_eq!(UNCONTROLLED_IMPORT_SCANS.get(), 0);
    assert_eq!(resolved, resolve(&snap, &inputs));
    drop(held);
    assert_eq!(budget.used(), 0);
}

#[test]
fn a_resolution_gives_what_the_uncontrolled_one_gives() {
    let store = store_with_imports(None);
    let snap = store.snapshot();
    let inputs = Inputs::default();
    let budget = Budget::unlimited();
    let (resolved, held) = resolve_run(&snap, &inputs, &budget, &|| Ok(())).unwrap();
    assert_eq!(resolved, resolve(&snap, &inputs));
    assert_eq!(resolved.imports.len(), inputs.max_imports);
    assert!(held.bytes() > 0);
}

#[test]
fn a_resolution_stops_when_it_is_cancelled() {
    let store = store_with_imports(None);
    let snap = store.snapshot();
    let budget = Budget::unlimited();
    let calls = Cell::new(0);
    let error = resolve_run(&snap, &Inputs::default(), &budget, &|| {
        calls.set(calls.get() + 1);
        anyhow::ensure!(calls.get() < 50, "reasoning cancelled");
        Ok(())
    })
    .unwrap_err();
    assert_eq!(error.to_string(), "reasoning cancelled");
    assert_eq!(calls.get(), 50, "it went on after it was cancelled");
    assert_eq!(budget.used(), 0);
}

/// The scans that find a statement or a graph's first quad pass over deleted rows, which
/// their visitors never see.
#[test]
fn a_resolution_stops_between_deleted_rows() {
    let excluded = "urn:excluded";
    let statements = format!("<urn:o> <{OWL_IMPORTS}> ?i");
    let of_graph = Inputs {
        data_graphs: vec![GraphRef::Default, GraphRef::Named(excluded.into())],
        imports: ImportMode::None,
        ..Default::default()
    };
    for (graph, pattern, inputs) in [
        (None, statements.clone(), Inputs::default()),
        (
            Some(excluded),
            format!("GRAPH <{excluded}> {{ {statements} }}"),
            of_graph,
        ),
    ] {
        let store = store_with_imports(graph);
        store.compact().unwrap();
        sparkles_core::sparql::update::update(
            &store,
            &format!("DELETE WHERE {{ {pattern} }}"),
            &Default::default(),
        )
        .unwrap();
        let snap = store.snapshot();
        assert_eq!(snap.delta.deletes(), IMPORTS, "{pattern}");
        let budget = Budget::unlimited();
        let calls = Cell::new(0);
        let error = resolve_run(&snap, &inputs, &budget, &|| {
            calls.set(calls.get() + 1);
            anyhow::ensure!(calls.get() < 1_000, "reasoning cancelled");
            Ok(())
        })
        .expect_err(&pattern);
        assert_eq!(error.to_string(), "reasoning cancelled");
        assert_eq!(calls.get(), 1_000, "it went on after it was cancelled");
        // and without a cancellation nothing deleted is found
        let (resolved, _held) = resolve_run(&snap, &inputs, &budget, &|| Ok(())).unwrap();
        assert_eq!(resolved, resolve(&snap, &inputs));
        assert!(resolved.imports.is_empty());
    }
}

#[test]
fn a_mapped_location_is_admitted_before_it_is_built() {
    const LOCATION: usize = 1 << 20;
    let store = store_with(1, None);
    let snap = store.snapshot();
    let entry = |from: &str| [(from.to_string(), "x".repeat(LOCATION))].into();
    let by_name = LocationMapping {
        names: entry("urn:missing:0"),
        ..Default::default()
    };
    let by_prefix = LocationMapping {
        prefixes: entry("urn:missing:"),
        ..Default::default()
    };
    for location_mapping in [by_name, by_prefix] {
        let inputs = Inputs {
            location_mapping,
            ..Default::default()
        };
        let budget = Budget::new(Some(LOCATION / 2));
        let (result, _, largest) =
            peak_and_largest_of(|| resolve_run(&snap, &inputs, &budget, &|| Ok(())));
        let error = result.unwrap_err();
        assert!(error.is::<MemoryLimitExceeded>(), "{error:#}");
        assert!(largest < LOCATION, "allocated {largest}");
        assert_eq!(budget.used(), 0);
    }
}

/// A run borrows its options, whose mapping can be large.
#[test]
fn a_dry_run_does_not_copy_its_location_mapping() {
    const LOCATION: usize = 32 << 20;
    let store = store_with(1, None);
    let mut opts = dry_run(256 << 20);
    opts.inputs.location_mapping.names = [("urn:unused".to_string(), "x".repeat(LOCATION))].into();
    let (result, _, largest) =
        peak_and_largest_of(|| materialize(&store, &Profile::Rdfs, &opts).map(drop));
    let error = result.unwrap_err();
    assert!(
        matches!(
            error.downcast_ref::<sparkles_core::Error>(),
            Some(sparkles_core::Error::DryRun(_))
        ),
        "{error:#}"
    );
    assert!(largest < LOCATION, "allocated {largest}");
}

/// The digest of a recorded program hashes this text.
#[test]
fn a_location_mapping_is_written_as_its_entries() {
    let mapping = LocationMapping {
        names: [("urn:a".to_string(), "urn:b".to_string())].into(),
        prefixes: [("urn:p:".to_string(), "file:\"q\"/".to_string())].into(),
    };
    let text = serde_json::to_string(&mapping).unwrap();
    let entries: Vec<MappingEntry> = mapping.clone().into();
    assert_eq!(text, serde_json::to_string(&entries).unwrap());
    assert_eq!(
        serde_json::from_str::<LocationMapping>(&text).unwrap(),
        mapping
    );
}

/// Before a first run, for an incremental one, and for the full run that follows an
/// attempt without enough memory.
#[test]
fn a_dry_run_admits_its_imports_and_frees_the_writer() {
    let store = store_with_imports(None);
    let extras = Extras::default();
    let since = store.snapshot().commit;
    let fallback = contract::ContractControls {
        handle_memory_fallback: true,
        ..Default::default()
    };
    let run = |since, limit, controls: &contract::ContractControls| {
        UNCONTROLLED_IMPORT_SCANS.set(0);
        let inc = Incremental { since, cache: None };
        let error = materialize_contract(
            &store,
            &Profile::Rdfs,
            &extras,
            inc,
            &dry_run(limit),
            controls,
        )
        .err();
        assert_eq!(UNCONTROLLED_IMPORT_SCANS.get(), 0);
        // the writer is free again
        drop(store.write());
        error
    };
    let default = contract::ContractControls::default();
    for since in [None, Some(since)] {
        for controls in [&default, &fallback] {
            let error = run(since, 256 << 10, controls).expect("the imports do not fit");
            assert!(error.is::<MemoryLimitExceeded>(), "{error:#}");
        }
        match run(since, 256 << 20, &default) {
            // an incremental run without a change opens no write to preview
            None => assert!(since.is_some()),
            Some(error) => assert!(
                matches!(
                    error.downcast_ref::<sparkles_core::Error>(),
                    Some(sparkles_core::Error::DryRun(_))
                ),
                "{error:#}"
            ),
        }
    }
}
