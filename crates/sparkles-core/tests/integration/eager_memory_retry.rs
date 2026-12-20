//! An automatic SELECT whose eager run exceeds its memory budget answers within it,
//! without disk spill, because automatic execution always streams (X14 stage 6) and the
//! cursor holds less than the eager join. SP2Bench v1.01 q4 joins articles of the same
//! journal before a FILTER and a DISTINCT keep few of the pairs. Eager execution holds the
//! whole join, and the cursor holds only the smaller join input and the distinct pairs.
//! As at 10M, the journals' sizes are skewed, so the join is much larger than the planner
//! estimates. Automatic execution used to run such a query eagerly and then retry it as a
//! cursor, and the retry and its `eagerMemoryRetry` counter are gone.
use oxrdf::Term;
use oxrdfio::RdfFormat;
use sparkles_core::io::Source;
use sparkles_core::sparql::{
    CursorOptions, ExecutionMode, QueryExecution, QueryOptions, query, query_execution,
};
use sparkles_core::store::{Store, StoreOptions};
use sparkles_core::{BudgetKind, Error};

const Q4: &str = include_str!("../fixtures/sp2b-q4.rq");

/// Eight journals of 200 articles each, and 992 journals of one article.
const JOURNALS: usize = 1000;
const ARTICLES: usize = 200;

fn fixture() -> Store {
    let store = Store::in_memory(StoreOptions::default());
    let mut data = String::from(
        "@prefix rdf: <http://www.w3.org/1999/02/22-rdf-syntax-ns#> .\n\
         @prefix bench: <http://localhost/vocabulary/bench/> .\n\
         @prefix dc: <http://purl.org/dc/elements/1.1/> .\n\
         @prefix foaf: <http://xmlns.com/foaf/0.1/> .\n\
         @prefix swrc: <http://swrc.ontoware.org/ontology#> .\n",
    );
    for j in 0..JOURNALS {
        let articles = if j < 8 { ARTICLES } else { 1 };
        for a in 0..articles {
            // authors recur across journals, so DISTINCT removes repeated pairs
            let person = (j * 17 + a) % 200;
            data.push_str(&format!(
                "<urn:article:{j}:{a}> rdf:type bench:Article ; dc:creator <urn:person:{person}> ; \
                 swrc:journal <urn:journal:{j}> .\n"
            ));
        }
    }
    for p in 0..200 {
        data.push_str(&format!("<urn:person:{p}> foaf:name \"Person {p:03}\" .\n"));
    }
    store
        .load(&[Source::from_bytes(
            data.into_bytes(),
            RdfFormat::Turtle,
            None,
        )])
        .unwrap();
    store
}

type Rows = Vec<Vec<Option<Term>>>;

fn sorted(rows: impl IntoIterator<Item = impl std::fmt::Debug>) -> Vec<String> {
    let mut out: Vec<String> = rows.into_iter().map(|r| format!("{r:?}")).collect();
    out.sort();
    out
}

/// The rows of an automatic execution, and its cursor plan when it ran as a cursor.
fn automatic(s: &Store, q: &str, opts: &QueryOptions) -> Result<(Rows, Option<String>), Error> {
    match query_execution(
        s.snapshot(),
        q,
        opts,
        &CursorOptions::default(),
        ExecutionMode::Auto,
    )? {
        QueryExecution::Select(mut c) => {
            let mut rows = Vec::new();
            while let Some(b) = c.next_batch()? {
                for i in 0..b.len() {
                    rows.push(b.row(i).unwrap().values().to_vec());
                }
            }
            Ok((rows, Some(c.plan_json()?)))
        }
        QueryExecution::Eager(r) => Ok((
            r.into_result()
                .rows()?
                .iter()
                // Independent assertion rows, matching the cursor fixture branch.
                .map(|row| row.values().to_vec())
                .collect(),
            None,
        )),
        _ => unreachable!("a SELECT"),
    }
}

/// A budget the eager join's 320,992 rows of seven columns exceed, while the planner
/// estimates a join that fits and the cursor's state fits too.
const MEMORY: u64 = 12 << 20;

#[test]
fn q4_beyond_the_eager_budget_streams_within_it_without_spill() {
    let s = fixture();
    let expected = sorted(
        query(s.snapshot(), Q4, &Default::default())
            .unwrap()
            .rows()
            .unwrap(),
    );
    assert!(expected.len() > 1000, "{}", expected.len());
    let opts = QueryOptions {
        max_memory_bytes: Some(MEMORY),
        no_cache: true,
        ..Default::default()
    };
    // Eager execution alone fails within the budget.
    let eager = query(s.snapshot(), Q4, &opts);
    assert!(
        matches!(&eager, Err(Error::BudgetExceeded(b)) if b.kind == BudgetKind::Memory),
        "{:?}",
        eager.err()
    );
    let (rows, plan) = automatic(&s, Q4, &opts).unwrap();
    assert_eq!(sorted(rows), expected);
    let plan = plan.expect("automatic execution streams");
    assert!(!plan.contains("eagerMemoryRetry"), "{plan}");
}

#[test]
fn a_cursor_that_cannot_hold_the_join_still_fails_within_the_budget() {
    let s = fixture();
    // ORDER BY over the join holds every row in the cursor's sort too, and without
    // spill the cursor exceeds the same budget.
    let q = Q4.replace("SELECT DISTINCT", "SELECT").replace(
        "FILTER (?name1<?name2)\n}",
        "FILTER (?name1<?name2)\n} ORDER BY (CONCAT(?name1, ?name2))",
    );
    let opts = QueryOptions {
        max_memory_bytes: Some(MEMORY),
        no_cache: true,
        ..Default::default()
    };
    assert!(matches!(
        automatic(&s, &q, &opts),
        Err(Error::BudgetExceeded(b)) if b.kind == BudgetKind::Memory
    ));
}

/// The cursor holds the smaller join input and the distinct pairs, which fit a budget
/// of 2 MiB, a sixth of the one that the eager join exceeds.
#[test]
fn the_cursor_answers_within_a_budget_far_below_the_eager_join() {
    let s = fixture();
    let expected = sorted(
        query(s.snapshot(), Q4, &Default::default())
            .unwrap()
            .rows()
            .unwrap(),
    );
    let opts = QueryOptions {
        max_memory_bytes: Some(2 << 20),
        no_cache: true,
        ..Default::default()
    };
    let (rows, plan) = automatic(&s, Q4, &opts).unwrap_or_else(|e| panic!("{e}"));
    assert!(plan.is_some(), "automatic execution streams");
    assert_eq!(sorted(rows), expected);
}

/// The same skewed join, this time through the resumable TSV serializer. The sink
/// retains no rows. Crossing a response budget must not turn a prefix into success.
#[test]
fn q4_tsv_handoff_keeps_the_query_and_response_budgets_independent() {
    use sparkles_core::sparql::results::{
        CursorWriteOptions, CursorWriter, Format, LimitedWriter, SolutionsFormat, WriteStep,
    };
    let store = fixture();
    let opts = QueryOptions {
        max_memory_bytes: Some(MEMORY),
        no_cache: true,
        ..Default::default()
    };
    for limit in [64 << 10, 1 << 20] {
        let start = std::time::Instant::now();
        let QueryExecution::Select(cursor) = query_execution(
            store.snapshot(),
            Q4,
            &opts,
            &CursorOptions::default(),
            ExecutionMode::Auto,
        )
        .unwrap() else {
            panic!("q4 must stream")
        };
        let mut writer = CursorWriter::select(
            *cursor,
            CursorWriteOptions {
                format: Format::Solutions(SolutionsFormat::Tsv),
                send: None,
                prefixes: vec![],
                metadata: None,
                ledger: None,
            },
        );
        let mut sink = Some(LimitedWriter::new(std::io::sink(), Some(limit), None));
        assert!(matches!(
            writer.write_until(&mut sink, 8192).unwrap(),
            WriteStep::Paused
        ));
        let handoff = start.elapsed();
        let prefix = writer.rows_written();
        assert!(prefix > 0);
        let result = writer.finish(&mut sink);
        let sink = sink.unwrap();
        assert!(sink.written() <= limit);
        assert!(writer.stats().mem_peak_bytes <= MEMORY);
        eprintln!(
            "q4 limit={limit} handoff={handoff:?} total={:?} prefix_rows={prefix} rows={} bytes={} peak={}",
            start.elapsed(),
            writer.rows_written(),
            sink.written(),
            writer.stats().mem_peak_bytes
        );
        let pairs = 200 * 199 / 2;
        if limit == 64 << 10 {
            let Err(error) = result else {
                panic!("response exceeded its cap")
            };
            assert!(
                matches!(sink.classify(error), Error::BudgetExceeded(b) if b.kind == BudgetKind::ResultBytes)
            );
            assert!((prefix..pairs).contains(&writer.rows_written()));
        } else {
            result.unwrap();
            assert_eq!(writer.rows_written(), pairs);
        }
    }
}
