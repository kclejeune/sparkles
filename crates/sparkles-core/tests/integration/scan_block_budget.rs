//! A cursor scan over an immutable snapshot keeps its place inside an index block
//! between batches without charging the block to the query, so a scan inside a plan no
//! longer makes a larger memory budget refuse a query that a smaller one answers
//! (roadmap item 1039). A scan that kept
//! its block charged it at a whole block's columns, about 1 MiB, once the budget had room
//! for it, and the rest of the query then had about 1 MiB less than under a slightly
//! smaller budget, under which the scan took no block.
use sparkles_core::index::BLOCK_ROWS;
use sparkles_core::io::Source;
use sparkles_core::sparql::{
    CursorOptions, ExecutionMode, QueryExecution, QueryOptions, query_execution,
};
use sparkles_core::store::{Store, StoreOptions};

const KIB: u64 = 1024;

/// `subjects` subjects, each of class `<urn:P>` with one name, in a compacted store
/// without a result cache.
fn fixture(subjects: usize) -> Store {
    let store = Store::in_memory(StoreOptions {
        result_cache_bytes: 0,
        ..StoreOptions::default()
    });
    let mut data = String::new();
    for i in 0..subjects {
        data.push_str(&format!(
            "<urn:s{i}> <http://www.w3.org/1999/02/22-rdf-syntax-ns#type> <urn:P> .\n\
             <urn:s{i}> <urn:name> \"n{i}\" .\n"
        ));
    }
    store
        .load(&[Source::from_bytes(
            data.into_bytes(),
            oxrdfio::RdfFormat::NTriples,
            None,
        )])
        .unwrap();
    store.compact().unwrap();
    store
}

/// A count over a path closure that starts at each subject of the class.
const COUNT: &str =
    "SELECT (COUNT(*) AS ?n) WHERE { ?s a <urn:P> . ?s (<urn:name>|<urn:none>)* ?v }";
/// The same closure's rows under a LIMIT that it does not fill.
const LIMIT: &str =
    "SELECT ?s ?v WHERE { ?s a <urn:P> . ?s (<urn:name>|<urn:none>)* ?v } LIMIT 100000000";

/// The rows and the peak charge of `query` under a budget of `kib` KiB, or the error.
fn run(store: &Store, query: &str, kib: u64, mode: ExecutionMode) -> Result<(u64, u64), String> {
    let options = QueryOptions {
        max_memory_bytes: Some(kib * KIB),
        no_cache: true,
        ..Default::default()
    };
    let execution = query_execution(
        store.snapshot(),
        query,
        &options,
        &CursorOptions::default(),
        mode,
    )
    .map_err(|e| e.to_string())?;
    match execution {
        QueryExecution::Select(mut cursor) => {
            let mut rows = 0;
            while let Some(batch) = cursor.next_batch().map_err(|e| e.to_string())? {
                for i in 0..batch.len() {
                    std::hint::black_box(batch.row(i).map_err(|e| e.to_string())?);
                }
                rows += batch.len() as u64;
            }
            Ok((rows, cursor.stats().mem_peak_bytes))
        }
        QueryExecution::Eager(result) => {
            let (rows, peak) = (result.result().len() as u64, result.result().mem_peak_bytes);
            for i in 0..rows as usize {
                std::hint::black_box(result.result().row(i).map_err(|e| e.to_string())?);
            }
            Ok((rows, peak))
        }
        _ => Err("not a SELECT".into()),
    }
}

/// Run `query` in `mode` at each budget of `budgets`, in order, reading every row's
/// values, and check that once it answers it answers at every larger budget, with the
/// same rows, and with `flat` a peak that grows by less than a block's charge. Returns
/// the number of budgets it answered at.
fn monotone(
    store: &Store,
    query: &str,
    mode: ExecutionMode,
    budgets: impl IntoIterator<Item = u64>,
    flat: bool,
) -> usize {
    let mut first: Option<(u64, u64, u64)> = None;
    let mut answered = 0;
    for kib in budgets {
        let result = run(store, query, kib, mode);
        match (&first, result) {
            (None, Ok((rows, peak))) => first = Some((kib, rows, peak)),
            (None, Err(_)) => continue,
            (Some((at, rows, peak)), Ok((n, p))) => {
                assert_eq!(n, *rows, "{mode:?} at {kib} KiB: rows");
                assert!(
                    !flat || p < peak + 256 * KIB,
                    "{mode:?}: the peak grew from {peak} at {at} KiB to {p} at {kib} KiB"
                );
            }
            (Some((at, _, _)), Err(e)) => {
                panic!("{mode:?} answered at {at} KiB and is refused at {kib} KiB: {e}")
            }
        }
        answered += 1;
    }
    answered
}

/// On 2,000 subjects the scan reads part of one block. A scan that kept its block was
/// refused the count under automatic and streaming execution at 1,216 and 1,280 KiB, and
/// the LIMIT in every mode at 1,152 and 1,216 KiB, while each answered within 512 KiB.
///
/// The unbounded Kleene closure (`COUNT`/`LIMIT`) uses striped SCC bitset DP (`path_tc`),
/// whose stripe width intentionally scales with available budget headroom (`room / 2`)
/// while staying monotone; the bounded-count path (`{0,2}`) exercises the same small scan
/// without adaptive bitset striping and pins the flat-peak guarantee (`< +256 KiB`).
#[test]
fn small_scan_answers_at_every_larger_budget() {
    let store = fixture(2_000);
    let budgets = || (512..=1_536).step_by(32);
    const COUNT_BOUNDED: &str =
        "SELECT (COUNT(*) AS ?n) WHERE { ?s a <urn:P> . ?s (<urn:name>|<urn:none>){0,2} ?v }";
    const LIMIT_BOUNDED: &str =
        "SELECT ?s ?v WHERE { ?s a <urn:P> . ?s (<urn:name>|<urn:none>){0,2} ?v } LIMIT 100000000";
    for mode in [ExecutionMode::Auto, ExecutionMode::Streaming] {
        assert!(
            monotone(&store, COUNT, mode, budgets(), false) > 0,
            "{mode:?}"
        );
        assert!(
            monotone(&store, COUNT_BOUNDED, mode, budgets(), true) > 0,
            "{mode:?} bounded"
        );
    }
    for mode in [
        ExecutionMode::Eager,
        ExecutionMode::Auto,
        ExecutionMode::Streaming,
    ] {
        assert!(
            monotone(&store, LIMIT, mode, budgets(), false) > 0,
            "{mode:?}"
        );
        assert!(
            monotone(&store, LIMIT_BOUNDED, mode, budgets(), true) > 0,
            "{mode:?} bounded"
        );
    }
}

/// With twice a block of subjects of the class, the scan reads at least one whole
/// block of 32,768 rows, since no block holds more. A scan that kept its block was
/// refused the count under streaming execution from 1,216 to 1,472 KiB, and under
/// automatic execution there too after it answered at 1,184 KiB, and the LIMIT under
/// streaming execution from 1,152 to 1,408 KiB, while each answered within 1,024 KiB.
#[test]
fn full_block_scan_answers_at_every_larger_budget() {
    let subjects = 2 * BLOCK_ROWS + 4_000;
    let store = fixture(subjects);
    let budgets = || (1_024..=1_600).step_by(32);
    for (query, mode) in [
        (COUNT, ExecutionMode::Streaming),
        (COUNT, ExecutionMode::Auto),
        (LIMIT, ExecutionMode::Streaming),
    ] {
        assert!(
            monotone(&store, query, mode, budgets(), true) > 0,
            "{mode:?}"
        );
    }
}

/// A scan at the root hands out its block's rows without copying them when room for a
/// whole block's columns is left, and copies them otherwise. Its peak grows where the
/// batches start to hold the block. Short values leave the decoding of each row room
/// beside the block, so the answers of this scan are monotone in the budget. A large
/// enough value can still be refused under a budget at which a copy would answer, which
/// roadmap item 1051 holds.
#[test]
fn root_scan_answers_at_every_larger_budget() {
    let store = fixture(2 * BLOCK_ROWS + 4_000);
    for mode in [ExecutionMode::Auto, ExecutionMode::Streaming] {
        let answered = monotone(
            &store,
            "SELECT ?s ?v WHERE { ?s <urn:name> ?v }",
            mode,
            (192..=2_048).step_by(128),
            false,
        );
        assert!(answered > 0, "{mode:?}");
    }
}

/// 40,000 subjects with one value each, the first a literal of `literal_kib` KiB.
fn large_literal(literal_kib: usize) -> Store {
    let store = Store::in_memory(StoreOptions {
        result_cache_bytes: 0,
        ..StoreOptions::default()
    });
    let mut data = String::new();
    for i in 0..40_000 {
        let value = if i == 0 {
            "x".repeat(literal_kib << 10)
        } else {
            format!("v{i}")
        };
        data.push_str(&format!("<urn:s{i}> <urn:p> \"{value}\" .\n"));
    }
    store
        .load(&[Source::from_bytes(
            data.into_bytes(),
            oxrdfio::RdfFormat::NTriples,
            None,
        )])
        .unwrap();
    store.compact().unwrap();
    store
}

/// A root scan whose first value is a literal of 300 KiB, read row by row. The decoding
/// of that literal needs memory beside the batch, so sharing a block takes room for a
/// whole block's columns while it charges only the columns it decoded. A cursor that
/// shared from a smaller room was refused at 960 and 1,024 KiB, where a copy of the rows
/// answered at 896 KiB. One that charged a whole block was refused at 1,216 and
/// 1,280 KiB.
#[test]
fn root_scan_decoding_a_large_literal_answers_at_every_larger_budget() {
    let store = large_literal(300);
    for mode in [ExecutionMode::Streaming, ExecutionMode::Auto] {
        let answered = monotone(
            &store,
            "SELECT ?s ?v WHERE { ?s <urn:p> ?v }",
            mode,
            (640..=2_048).step_by(64),
            false,
        );
        assert!(answered > 0, "{mode:?}");
    }
}

/// A 1,344 KiB literal crosses the fixed block-plus-batch sharing threshold (~1,157 KiB).
/// Bounding the shared-block headroom by the store's maximum row decode size keeps
/// streaming and automatic execution monotone across the sharing transition.
#[test]
fn root_scan_decoding_a_very_large_literal_answers_at_every_larger_budget() {
    let store = large_literal(1_344);
    for mode in [ExecutionMode::Streaming, ExecutionMode::Auto] {
        let answered = monotone(
            &store,
            "SELECT ?s ?v WHERE { ?s <urn:p> ?v }",
            mode,
            (1_536..=4_096).step_by(128),
            false,
        );
        assert!(answered > 0, "{mode:?}");
    }
}

/// Single-column native JSON streaming holds vocabulary reconstruction scratch beside
/// term decode credit. Bounding headroom by both keeps one-column scans monotone across
/// the sharing transition for a 1,344 KiB literal.
#[test]
fn root_scan_single_column_native_json_writer_answers_at_every_larger_budget() {
    let store = large_literal(1_344);
    let query = "SELECT ?v WHERE { ?s <urn:p> ?v }";
    let mut first: Option<u64> = None;
    for kib in (2_048..=20_480).step_by(1_024) {
        let options = QueryOptions {
            max_memory_bytes: Some(kib * KIB),
            no_cache: true,
            ..Default::default()
        };
        let result = query_execution(
            store.snapshot(),
            query,
            &options,
            &CursorOptions::default(),
            ExecutionMode::Streaming,
        )
        .and_then(|exec| match exec {
            QueryExecution::Select(mut cursor) => {
                sparkles_core::sparql::results::write_cursor_native_json(
                    &mut cursor,
                    std::io::sink(),
                    None,
                    None,
                )
                .map(|_| ())
            }
            _ => unreachable!("streaming SELECT returns Select cursor"),
        });
        match (first, result) {
            (None, Ok(())) => first = Some(kib),
            (None, Err(_)) => continue,
            (Some(_), Ok(())) => {}
            (Some(at), Err(e)) => {
                panic!("native JSON writer answered at {at} KiB and was refused at {kib} KiB: {e}")
            }
        }
    }
    assert!(first.is_some(), "expected single-column writer to answer");
}
