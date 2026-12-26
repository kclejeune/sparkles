//! A run resolves its input graphs within its memory limit and its cancellation, before
//! and under the writer lock.
use super::*;
use crate::budget::Budget;
use crate::inputs::{OWL_IMPORTS, UNCONTROLLED_IMPORT_SCANS, resolve, resolve_run};
use sparkles_core::io::{RdfFormat, Source};
use sparkles_core::store::{Store, StoreOptions};
use std::cell::Cell;
use std::fmt::Write;

const IMPORTS: usize = 20_000;

/// A store with one inference, and `IMPORTS` imports in the default graph or in `graph`.
fn store_with_imports(graph: Option<&str>) -> Store {
    let store = Store::in_memory(StoreOptions::default());
    let mut text = String::from(
        "<urn:C> <http://www.w3.org/2000/01/rdf-schema#subClassOf> <urn:B> .\n\
         <urn:x> <http://www.w3.org/1999/02/22-rdf-syntax-ns#type> <urn:C> .\n",
    );
    let graph = graph.map_or(String::new(), |g| format!("<{g}> "));
    for i in 0..IMPORTS {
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
